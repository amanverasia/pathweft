package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** D-99: the muted chats of this phone — set, remove, the owner they are bound to, and an unreadable value. */
class MutedChatsTest {
    private val anna = ChatKey("anna", false)
    private val lake = ChatKey("lake", true)
    private val owner = "owner-one"
    private val other = "owner-two"

    @Test fun settingMutesAndUnsettingUnmutes() {
        val muted = MutedChats(owner).set(owner, anna, on = true)
        assertTrue(muted.isMuted(owner, anna))
        assertFalse(muted.isMuted(owner, lake))
        assertFalse(muted.set(owner, anna, on = false).isMuted(owner, anna))
        // Muting again, and unmuting what is not muted, change nothing further.
        assertEquals(muted, muted.set(owner, anna, on = true))
        assertEquals(muted, muted.set(owner, lake, on = false))
    }

    @Test fun groupsAndPeopleWithTheSameIdAreDifferentChats() {
        val muted = MutedChats(owner).set(owner, anna, on = true)
        assertFalse(muted.isMuted(owner, ChatKey("anna", true)))
        assertEquals(muted.set(owner, lake, on = true).keys, setOf(anna, lake))
    }

    @Test fun removingAGoneChatTakesItsMuteWithIt() {
        val muted = MutedChats(owner).set(owner, anna, on = true).set(owner, lake, on = true)
        val after = muted.remove(anna)
        assertFalse(after.isMuted(owner, anna))
        assertTrue(after.isMuted(owner, lake))
        assertEquals("owner", owner, after.owner)
        // Removing what is not there changes nothing.
        assertEquals(after, after.remove(anna))
    }

    @Test fun anotherOwnerIsNotMutedAndTheirFirstChangeOverwritesTheList() {
        val muted = MutedChats(owner).set(owner, anna, on = true).set(owner, lake, on = true)
        assertFalse("the saved owner no longer matches, so nothing is muted", muted.isMuted(other, anna))
        assertFalse(muted.isMuted("", anna))
        val replaced = muted.set(other, lake, on = true)
        assertEquals(other, replaced.owner)
        assertTrue(replaced.isMuted(other, lake))
        assertFalse("the old owner's mutes are gone with the overwrite", replaced.isMuted(other, anna))
        // Unmuting as the new owner likewise starts from that owner's empty list.
        assertEquals(MutedChats(other), muted.set(other, lake, on = false))
    }

    @Test fun anEmptyOwnerChangesNothing() {
        val muted = MutedChats(owner).set(owner, anna, on = true)
        assertEquals(muted, muted.set("", lake, on = true))
        assertEquals(muted, muted.set("", anna, on = false))
        assertEquals(MutedChats(), MutedChats().set("", anna, on = true))
    }

    @Test fun theSavedValueRoundTripsOwnerAndKeys() {
        val muted = MutedChats(owner).set(owner, anna, on = true).set(owner, lake, on = true)
        val decoded = MutedChats.decode(muted.encode())
        assertEquals(muted, decoded)
        assertTrue(decoded.isMuted(owner, anna))
        assertTrue(decoded.isMuted(owner, lake))
        assertEquals(MutedChats(owner), MutedChats.decode(MutedChats(owner).encode()))
    }

    @Test fun anUnreadableValueMutesNothing() {
        for (bad in listOf(null, "", "not json", "[]", """{"owner":7,"keys":"anna"}""",
            """{"owner":"o","keys":[7,null,"","anna","contact:","other:x","group:bad"]}""")) {
            val decoded = MutedChats.decode(bad)
            assertFalse(bad, decoded.isMuted("o", anna))
            assertFalse(bad, decoded.isMuted(owner, lake))
        }
        // In a partly readable list only the well-formed keys survive: a group key, not a bare id.
        val partial = MutedChats.decode("""{"owner":"o","keys":["anna","group:lake","contact:anna"]}""")
        assertEquals(setOf(ChatKey("lake", true), ChatKey("anna", false)), partial.keys)
        assertEquals("o", partial.owner)
    }
}
