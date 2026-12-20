package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.util.concurrent.RejectedExecutionException

class InternetSaveTest {
    private val saving = InternetSave()
    private val calls = mutableListOf<String>()
    private val active = """{"contacts":[{"contact":"peer","public_key":"remote","state":"active"}]}"""
    private val added = JSONObject("""{"ok":true,"result":{"added":true}}""")

    private fun save(
        running: Boolean = true,
        status: String = active,
        blocks: String = """{"ok":true,"result":{"blocked":[]}}""",
        settings: String = """{"contacts":["remote"]}""",
    ) = saving.save("remote", running, { command ->
        calls.add(command)
        when (command) {
            "internet_status" -> JSONObject().put("ok", true).put("result", JSONObject(status))
            "contact_blocks" -> JSONObject(blocks)
            else -> error("Unexpected command")
        }
    }, { key ->
        assertEquals("remote", key)
        calls.add("add")
        added
    }, {
        calls.add("settings")
        settings
    })

    private fun assertSkipped(reply: JSONObject) {
        assertTrue(reply.getBoolean("ok"))
        assertFalse(reply.getJSONObject("result").getBoolean("added"))
    }

    @Test fun earlierDeleteSkipsAdd() {
        assertSkipped(save(status = """{"contacts":[]}"""))
        assertEquals(listOf("internet_status"), calls)
    }

    @Test fun inactiveRowSkipsAdd() {
        assertSkipped(save(status = active.replace("\"active\"", "\"pending\"")))
        assertEquals(listOf("internet_status"), calls)
    }

    @Test fun stoppedNodeSkipsAllCalls() {
        assertSkipped(save(running = false))
        assertTrue(calls.isEmpty())
    }

    private fun assertBlocked(reply: JSONObject) {
        assertFalse(reply.getBoolean("ok"))
        assertEquals("blocked or block list unavailable", reply.getString("error"))
        assertEquals(listOf("internet_status", "contact_blocks"), calls)
    }

    @Test fun earlierBlockRefusesAddEvenWhileActive() {
        assertBlocked(save(blocks = """{"ok":true,"result":{"blocked":["peer"]}}"""))
    }

    @Test fun unreadableBlockListRefusesAdd() {
        assertBlocked(save(blocks = """{"ok":false}"""))
    }

    @Test fun activeUnblockedContactIsAddedThenVerified() {
        assertSame(added, save())
        assertEquals(listOf("internet_status", "contact_blocks", "add", "settings"), calls)
    }

    @Test fun successfulAddWithoutSavedKeyIsRefused() {
        val reply = save(settings = """{"contacts":["other"]}""")
        assertFalse(reply.getBoolean("ok"))
        assertEquals("settings not saved", reply.getString("error"))
        assertEquals(listOf("internet_status", "contact_blocks", "add", "settings"), calls)
    }

    @Test fun duplicateWaitsForSuccessAndRefusalWaitsForClear() {
        val queued = mutableListOf<(JSONObject) -> Unit>()
        fun enqueue() = saving.enqueue("remote") { queued.add(it) }
        enqueue()
        enqueue()
        assertEquals(1, queued.size)
        queued.first()(added)
        enqueue()
        assertEquals(2, queued.size)
        queued.last()(JSONObject().put("ok", false))
        enqueue()
        assertEquals(2, queued.size)
        saving.clear()
        enqueue()
        assertEquals(3, queued.size)
    }

    @Test fun rejectedSubmissionCanRetryImmediately() {
        saving.enqueue("remote") { throw RejectedExecutionException() }
        var retried = false
        saving.enqueue("remote") { retried = true }
        assertTrue(retried)
    }
}
