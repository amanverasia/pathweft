package org.estudely.pathweft

import java.io.File
import java.util.UUID
import org.json.JSONArray
import org.junit.Assert.*
import org.junit.Test

class MessageNoticeTest {
    private val personal = ChatKey("contact", false)
    private val group = ChatKey("group", true)

    @Test fun privateSnapshotSurvivesRestartAndSkipsFullyReadChats() {
        val notice = MessageNotice()
        notice.include(personal, setOf("seen"), setOf("seen"))
        assertTrue(notice.empty)
        notice.include(group, setOf("first", "second"), emptySet())
        assertEquals(mapOf(group to setOf("first", "second")), MessageNotice.covered(notice.encode(), notice.token))
    }

    @Test fun onlyMessagesAtPostTimeBecomeRead() {
        val incoming = mutableSetOf("first")
        val notice = MessageNotice()
        notice.include(personal, incoming, emptySet())
        notice.include(group, setOf("other"), emptySet())
        val saved = notice.encode()
        incoming.add("later")
        val prefs = mapOf(MessageNotice.PREF to saved, personal.storageKey to JSONArray(listOf("previous")).toString())
        val changes = MessageNotice.changes(prefs, notice.token) { incoming }
        val read = ChatInbox.ids(JSONArray(changes.getValue(personal.storageKey)))
        assertEquals(setOf("previous", "first"), read)
        assertEquals(setOf("later"), incoming - read)
        assertEquals(setOf("other"), ChatInbox.ids(JSONArray(changes.getValue(group.storageKey))))
        assertTrue(changes.containsKey(MessageNotice.PREF))
        assertNull(changes[MessageNotice.PREF])
        assertTrue(MessageNotice.changes(prefs + changes, notice.token) { null }.isEmpty())
    }

    @Test fun staleActionDoesNotConsumeReplacement() {
        val current = MessageNotice()
        current.include(personal, setOf("later"), emptySet())
        val prefs = mapOf(MessageNotice.PREF to current.encode())
        assertTrue(MessageNotice.changes(prefs, MessageNotice().token) { null }.isEmpty())
    }

    @Test fun offlineOverflowKeepsTheSnapshotBeforeObsoleteReads() {
        val current = MessageNotice()
        val live = (1..64).map { "current$it" }.toSet()
        current.include(personal, live, emptySet())
        val prefs = mapOf(MessageNotice.PREF to current.encode(), personal.storageKey to JSONArray(listOf("old")).toString())
        val changes = MessageNotice.changes(prefs, current.token) { null }
        assertEquals(live, ChatInbox.ids(JSONArray(changes.getValue(personal.storageKey))))
    }

    @Test fun focusedChatIsExcludedEvenWhenAnotherChatNotifies() {
        val notice = MessageNotice()
        notice.include(personal, setOf("first"), emptySet(), personal)
        assertTrue(notice.empty)
        notice.include(group, setOf("second"), emptySet(), personal)
        assertEquals(setOf(group), MessageNotice.covered(notice.encode(), notice.token)!!.keys)
    }

    @Test fun failedSnapshotStillPostsPlainAlertAndDiscardsPreviousAction() {
        for (fail in listOf(false, true)) {
            val posted = mutableListOf<String?>()
            var discarded = false
            ChatNotifications.postMessage({ if (fail) error("unavailable") else null }, { discarded = true }) {
                posted.add(it)
            }
            assertTrue(discarded)
            assertEquals(listOf<String?>(null), posted)
        }
    }

    @Test fun broadcastUsesOnlyOpaqueActionWithoutExtras() {
        val notice = MessageNotice()
        notice.include(personal, setOf("private"), emptySet())
        assertEquals(4, UUID.fromString(notice.token).version())
        // JVM Android stubs cannot construct Intent. Guard the complete broadcast construction.
        val source = File("src/main/java/org/estudely/pathweft/ChatNotifications.kt").readText()
        val compact = source.filterNot { it.isWhitespace() }
        val broadcast = compact.substringAfter("valread=").substringBefore("valaction=")
        assertEquals("Intent(context,MarkReadReceiver::class.java).setAction(token)", broadcast)
        assertTrue(compact.contains("PendingIntent.getBroadcast(context,id,read,PendingIntent.FLAG_IMMUTABLE)"))
    }
}
