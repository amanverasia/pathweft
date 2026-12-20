package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class AppInboxUseTest {
    private class MemoryStore(var failWrites: Boolean = false) : KeyValueStore {
        val data = LinkedHashMap<String, String>()
        override fun getString(key: String, default: String?): String? = data[key] ?: default
        override fun putString(key: String, value: String): Boolean {
            if (failWrites) return false
            data[key] = value
            return true
        }
        override fun putStrings(entries: Map<String, String>): Boolean {
            if (failWrites) return false
            data.putAll(entries)
            return true
        }
    }

    private fun listing() = JSONObject()
        .put("app_share_messages", 16).put("app_share_bytes", 524288).put("app_total_bytes", 786432)
        .put("app_places_left", 31).put("app_bytes", 40_000).put("apps_full", false)
        .put("shares", JSONArray()
            .put(JSONObject().put("channel", "org.example.chat").put("messages", 16).put("bytes", 30_000)
                .put("full", true).put("expired", 0))
            .put(JSONObject().put("channel", "org.made.up").put("messages", 1).put("bytes", 2_000)
                .put("full", false).put("expired", 3))
            .put(JSONObject().put("channel", "org.gone.app").put("messages", 0).put("bytes", 0)
                .put("full", false).put("expired", 1)))

    @Test fun rowsShowUseLimitsExpiryAndUnapprovedNames() {
        val listing = listing()
        val limits = AppInboxUse.limits(listing)
        val shares = AppInboxUse.shares(listing)
        assertEquals(3, shares.size)
        assertEquals(
            "org.example.chat\n16 of 16 messages · 30 KiB of 512 KiB · full: new messages for it are refused",
            AppInboxUse.describe(shares[0], limits, approvedApp = true),
        )
        assertEquals(
            "org.made.up\n1 of 16 messages · 2 KiB of 512 KiB\n3 messages deleted after 7 days since Pathweft started\n" +
                "No app here was approved for this name",
            AppInboxUse.describe(shares[1], limits, approvedApp = false),
        )
        assertTrue(AppInboxUse.describe(shares[2], limits, approvedApp = false)
            .contains("1 message deleted after 7 days"))
        assertEquals("Apps use 40 KiB of 768 KiB; 31 app places left.", AppInboxUse.summary(limits))
        val full = AppInboxUse.limits(listing.put("apps_full", true).put("app_places_left", 0))
        assertTrue(AppInboxUse.summary(full).endsWith("New app messages are refused until some are read and deleted."))
    }

    @Test fun anOldNodeWithoutSharesShowsNothing() {
        assertTrue(AppInboxUse.shares(JSONObject().put("entries", JSONArray())).isEmpty())
    }

    @Test fun removedAppsStayPendingUntilDoneAndRefuseOtherNames() {
        val store = MemoryStore()
        val removed = RemovedApps(store)
        assertTrue(removed.add("org.example.chat"))
        assertTrue(removed.add("org.example.chat"))
        assertTrue(removed.add("org.example.notes"))
        assertEquals(listOf("org.example.chat", "org.example.notes"), RemovedApps(store).pending())
        assertTrue(removed.done("org.example.chat"))
        assertEquals(listOf("org.example.notes"), removed.pending())
        assertThrows(IllegalArgumentException::class.java) { removed.add("NotAChannel") }
        store.failWrites = true
        assertFalse(removed.add("org.example.third"))
        assertEquals(listOf("org.example.notes"), removed.pending())
    }

    @Test fun outboxCancelsStayPendingUntilDoneAndAreKeptApartFromRemovedApps() {
        val store = MemoryStore()
        val cancels = PendingOutboxCancels(store)
        val removed = RemovedApps(store)
        // A revoke is only a cancel of waiting outbox entries: the inbox messages stay (decision 8).
        assertTrue(cancels.add("org.example.chat"))
        assertTrue(cancels.add("org.example.chat"))
        assertEquals(listOf("org.example.chat"), PendingOutboxCancels(store).pending())
        assertTrue(removed.pending().isEmpty())
        // An uninstall is both: the inbox messages are deleted and the outbox entries cancelled.
        assertTrue(removed.add("org.example.notes"))
        assertTrue(cancels.add("org.example.notes"))
        assertEquals(listOf("org.example.chat", "org.example.notes"), cancels.pending())
        assertEquals(listOf("org.example.notes"), removed.pending())
        // Each list leaves a name only when its own cleanup is confirmed.
        assertTrue(removed.done("org.example.notes"))
        assertEquals(listOf("org.example.chat", "org.example.notes"), cancels.pending())
        assertTrue(cancels.done("org.example.chat"))
        assertEquals(listOf("org.example.notes"), cancels.pending())
        assertThrows(IllegalArgumentException::class.java) { cancels.add("NotAChannel") }
        store.failWrites = true
        assertFalse(cancels.add("org.example.third"))
        assertEquals(listOf("org.example.notes"), cancels.pending())
    }

    /** Android changes its copy in memory even when the file cannot be written, so a listed name can be unsaved. */
    @Test fun aNameIsSavedAgainAfterAFailedSave() {
        val file = mutableMapOf<String, String>()
        var diskFull = true
        val store = object : KeyValueStore {
            private val memory = mutableMapOf<String, String>()
            override fun getString(key: String, default: String?): String? = memory[key] ?: default
            override fun putString(key: String, value: String): Boolean {
                memory[key] = value
                if (!diskFull) file += memory
                return !diskFull
            }
            override fun putStrings(entries: Map<String, String>): Boolean = entries.all { (k, v) -> putString(k, v) }
        }
        val removed = RemovedApps(store)
        assertFalse(removed.add("org.example.chat"))
        assertFalse("still only in memory", removed.add("org.example.chat"))
        diskFull = false
        assertTrue(removed.add("org.example.chat"))
        assertEquals("""["org.example.chat"]""", file["removed_apps"])
        val cancels = PendingOutboxCancels(store)
        assertTrue(cancels.add("org.example.chat"))
        diskFull = true
        assertFalse(cancels.done("org.example.chat"))
        assertFalse(cancels.clearedFor("org.example.chat") {})
        diskFull = false
        assertTrue(cancels.clearedFor("org.example.chat") { cancels.done("org.example.chat") })
    }

    @Test fun aNewInstallationWaitsForTheCleanupOfTheOldOne() {
        val removed = RemovedApps(MemoryStore())
        var runs = 0
        assertTrue(removed.clearedFor("org.example.chat") { runs++ })
        removed.add("org.example.chat")
        assertTrue("another app does not wait", removed.clearedFor("org.example.notes") { runs++ })
        assertEquals(0, runs)
        assertFalse(removed.clearedFor("org.example.chat") { runs++ })
        assertTrue(removed.clearedFor("org.example.chat") { runs++; removed.done("org.example.chat") })
        assertTrue(removed.clearedFor("org.example.chat") { runs++ })
        assertEquals("not again once it is done", 2, runs)
    }
}
