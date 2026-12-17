package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ContactBlocksTest {
    private val aliceId = "1".repeat(64)
    private val aliceKey = "a".repeat(128)
    private val bobId = "2".repeat(64)
    private val bobKey = "b".repeat(128)
    private val carolId = "3".repeat(64)
    private val strangerId = "4".repeat(64)

    @Test fun parseBlockedIdsHandlesResultDirectAndEmpty() {
        val wrapped = JSONObject().put("ok", true)
            .put("result", JSONObject().put("blocked", JSONArray().put(aliceId).put(bobId).put(JSONObject.NULL)))
        assertEquals(setOf(aliceId, bobId), ContactBlocks.parseBlockedIds(wrapped))

        val direct = JSONObject().put("blocked", JSONArray().put(carolId))
        assertEquals(setOf(carolId), ContactBlocks.parseBlockedIds(direct))

        assertTrue(ContactBlocks.parseBlockedIds(JSONObject()).isEmpty())
    }

    @Test fun buildSectionsSplitsSortsCleansNamesAndIncludesUnpinnedBlocks() {
        val pinned = listOf(
            ContactChoices.Entry(bobKey, bobId, null),
            ContactChoices.Entry(aliceKey, aliceId, null),
            // Duplicate ID ignored; bad entry without ID ignored.
            ContactChoices.Entry(aliceKey, aliceId, null),
            ContactChoices.Entry("bad", null, "old key"),
        )
        val names = mapOf(
            aliceKey to "Alice\n\u202EFake",
            bobKey to "Bob",
        )
        val labels = mapOf(
            bobKey to "11111111-1111-4111-8111-111111111111",
        )
        val sections = ContactBlocks.buildSections(
            pinned = pinned,
            blockedIds = setOf(bobId, strangerId),
            names = names,
            mailboxLabels = labels,
        )

        assertEquals(1, sections.active.size)
        val activeAlice = sections.active[0]
        assertEquals(aliceId, activeAlice.id)
        assertEquals("Alice Fake", activeAlice.name)
        assertFalse(activeAlice.blocked)
        assertFalse(activeAlice.hasMailboxLabel)

        assertEquals(2, sections.blocked.size)
        // Named pinned contact sorts before unnamed unpinned contact.
        assertEquals(bobId, sections.blocked[0].id)
        assertEquals("Bob", sections.blocked[0].name)
        assertTrue(sections.blocked[0].blocked)
        assertTrue(sections.blocked[0].hasMailboxLabel)

        assertEquals(strangerId, sections.blocked[1].id)
        assertNull(sections.blocked[1].key)
        assertNull(sections.blocked[1].name)
        assertTrue(sections.blocked[1].blocked)
        assertFalse(sections.blocked[1].hasMailboxLabel)
    }

    @Test fun rowTextAndConfirmDialogsArePlainAndHonest() {
        val activeWithLabel = ContactBlocks.Entry(aliceId, aliceKey, "Alice", blocked = false, hasMailboxLabel = true)
        assertEquals(
            "Alice · ${"1".repeat(12)}…\nTap to block · mailbox label active",
            ContactBlocks.describeActive(activeWithLabel),
        )
        assertTrue(ContactBlocks.blockConfirmMessage(activeWithLabel).contains("mailbox deposit label will also be removed"))

        val activeNoLabel = ContactBlocks.Entry(aliceId, aliceKey, null, blocked = false, hasMailboxLabel = false)
        assertEquals(
            "Contact ${"1".repeat(12)}…\nTap to block",
            ContactBlocks.describeActive(activeNoLabel),
        )
        assertFalse(ContactBlocks.blockConfirmMessage(activeNoLabel).contains("mailbox deposit label"))

        val blockedWithLabel = ContactBlocks.Entry(bobId, bobKey, "Bob", blocked = true, hasMailboxLabel = true)
        val blockedText = ContactBlocks.describeBlocked(blockedWithLabel)
        assertTrue(blockedText.contains("Blocked · messages dropped with no receipt"))
        assertTrue(blockedText.contains("Mailbox label is being removed at your relay"))
        assertFalse(blockedText.contains("sync when online"))
        assertTrue(blockedText.endsWith("Tap to unblock"))
        assertTrue(ContactBlocks.unblockConfirmMessage(blockedWithLabel).contains("never used again"))
        assertTrue(ContactBlocks.blockConfirmMessage(activeWithLabel).contains("still waiting will be cancelled"))

        val blockedUnpinned = ContactBlocks.Entry(strangerId, null, null, blocked = true, hasMailboxLabel = false)
        assertFalse(ContactBlocks.describeBlocked(blockedUnpinned).contains("Mailbox label is being removed"))
        assertTrue(ContactBlocks.unblockConfirmMessage(blockedUnpinned).contains("They are not your contact"))
    }

    /** E-66: a blocked group member who is not a contact has the name from the group, and is never called a contact. */
    @Test fun aBlockedGroupMemberWhoIsNotAContactIsNamedFromTheGroup() {
        val sections = ContactBlocks.buildSections(emptyList(), setOf(strangerId, carolId), emptyMap(), emptyMap(),
            blockedNames = mapOf(strangerId to "Ravi\u202E"))
        val ravi = sections.blocked.single { it.id == strangerId }
        assertEquals("Ravi", ravi.name)
        assertEquals("Ravi · ${"4".repeat(12)}…", ContactBlocks.displayName(ravi))
        val unnamed = sections.blocked.single { it.id == carolId }
        assertEquals("${"3".repeat(12)}…", ContactBlocks.displayName(unnamed))
        // Not said to be a group member: a contact who was deleted may share no group (E-66 review L4).
        assertTrue(ContactBlocks.describeBlocked(ravi).contains("Not a contact · blocked: their messages in groups you share are hidden here"))
        assertFalse(ContactBlocks.describeBlocked(ravi).contains("Group member"))
        assertFalse(ContactBlocks.describeBlocked(ravi).contains("dropped with no receipt"))
        val block = ContactBlocks.blockConfirmMessage(ravi)
        assertTrue(block, block.contains("in your groups are hidden") && block.contains("not told"))
        assertFalse(block.contains("Contact "))
        val unblock = ContactBlocks.unblockConfirmMessage(ravi)
        assertTrue(unblock, unblock.contains("If you share a group, their messages there show here again, also the earlier ones")
            && unblock.contains("stays hidden"))
    }

    @Test fun resultSummariesAndMailboxKeyFilteringWork() {
        assertTrue(
            ContactBlocks.blockResultSummary(JSONObject().put("mailbox_label_removed", true))
                .contains("mailbox deposit label was removed"),
        )
        assertTrue(
            ContactBlocks.blockResultSummary(
                JSONObject().put("mailbox_label_removed", false).put("mailbox_label_pending", true),
            ).contains("keeps trying to remove"),
        )
        assertFalse(
            ContactBlocks.blockResultSummary(
                JSONObject().put("mailbox_label_pending", true),
            ).contains("sync mailbox labels"),
        )
        assertTrue(
            ContactBlocks.blockResultSummary(JSONObject())
                .contains("dropped with no receipt"),
        )
        // Waiting messages that were cancelled are reported (D-18), with the node stopped or running.
        assertTrue(
            ContactBlocks.blockResultSummary(JSONObject().put("cancelled_messages", 2))
                .endsWith("2 waiting messages to them were cancelled."),
        )
        assertTrue(
            ContactBlocks.blockResultSummary(JSONObject().put("cancelled_messages", 1))
                .endsWith("1 waiting message to them was cancelled."),
        )

        assertEquals("Contact unblocked.", ContactBlocks.unblockResultSummary(JSONObject()))
        assertTrue(
            ContactBlocks.unblockResultSummary(
                JSONObject().put("mailbox_sync", JSONObject().put("added", 1).put("removed", 0)),
            ).contains("1 added, 0 removed"),
        )
        assertTrue(
            ContactBlocks.unblockResultSummary(
                JSONObject().put("mailbox_label_sync_error", "timeout"),
            ).contains("timeout"),
        )

        val pinned = listOf(
            ContactChoices.Entry(aliceKey, aliceId, null),
            ContactChoices.Entry(bobKey, bobId, null),
        )
        val blockedKeys = ContactBlocks.blockedContactKeys(pinned, setOf(bobId, strangerId))
        assertEquals(setOf(bobKey), blockedKeys)
        assertEquals(listOf(aliceKey), ContactBlocks.activeContactKeys(listOf(aliceKey, bobKey), blockedKeys))
        assertEquals(aliceKey, ContactBlocks.contactKeyForId(pinned, aliceId))
        assertNull(ContactBlocks.contactKeyForId(pinned, strangerId))
    }

    @Test fun thirdPartyAppsCannotInvokeBlockOperations() {
        for (op in listOf("contact_block", "contact_unblock", "contact_blocks")) {
            assertThrows(IllegalStateException::class.java) {
                AppAccessProtocol.expectedFields(op)
            }
        }
    }
}
