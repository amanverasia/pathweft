package org.estudely.pathweft

import android.Manifest
import android.app.Application
import android.os.Build
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * D-99 (M2): muting while the message notice is showing, behaviourally. [ChatCenter] is built with fake node
 * answers and the real preferences, so every case runs the same code as on the phone: the muted chat leaves
 * the snapshot, is never named, counted, marked read or offered Reply, and a showing "Reply not sent" notice
 * is never touched. Disposable emulator only; every preference file touched is restored afterwards.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class MuteNoticeTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val app = context.applicationContext as Application
    private val read = context.getSharedPreferences("chat_read", 0)
    private val owner: String get() = NodeController.publicIdentity.getString("id")

    private val anna = ChatKey("a".repeat(64), false)
    private val walkers = ChatKey("b".repeat(64), true)
    private val ravi = ChatKey("c".repeat(64), false)

    private var savedRead: Map<String, *> = emptyMap<String, Any>()
    private var savedMutes: Map<String, *> = emptyMap<String, Any>()
    private var savedDrafts: Map<String, *> = emptyMap<String, Any>()
    private var savedNames: Map<String, *> = emptyMap<String, Any>()

    /** Two personal conversations, one muted; the node's answers are fakes, everything else is real. */
    private val center by lazy {
        ChatCenter(app,
            personal = {
                JSONObject().put("ok", true).put("result", JSONObject()
                    .put("conversations", JSONArray()
                        .put(JSONObject().put("contact", anna.id).put("incoming", JSONArray().put("am1"))
                            .put("last", JSONObject().put("kind", "message").put("text", "hi")
                                .put("author", anna.id).put("received_at_ms", 2)))
                        .put(JSONObject().put("contact", ravi.id).put("incoming", JSONArray().put("rm1"))
                            .put("last", JSONObject().put("kind", "message").put("text", "hello")
                                .put("author", ravi.id).put("received_at_ms", 1))))
                    .put("contacts", JSONArray().put(anna.id).put(ravi.id)))
            },
            scoped = { JSONObject().put("ok", true).put("result", JSONObject().put("groups", JSONArray())) },
            invitations = { JSONObject().put("ok", true).put("result", JSONObject().put("invitations", JSONArray())) })
    }

    @Before fun prepare() {
        if (Build.VERSION.SDK_INT >= 33) {
            instrumentation.uiAutomation.grantRuntimePermission(context.packageName, Manifest.permission.POST_NOTIFICATIONS)
        }
        Terms.agree(context)
        NodeController.initialize(context)
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
        await("the own identity") { NodeController.publicIdentity.optString("id").length == 64 }
        savedRead = read.all
        savedMutes = context.getSharedPreferences("chat_mutes", 0).all
        savedDrafts = context.getSharedPreferences("reply_drafts", 0).all
        savedNames = context.getSharedPreferences("notice_names", 0).all
        for (file in listOf("chat_read", "chat_mutes", "reply_drafts")) {
            context.getSharedPreferences(file, 0).edit().clear().commit()
        }
        ChatNotifications.cancelMessage(context)
        NoticeNames.set(context, true)
    }

    @After fun restore() {
        runCatching { ChatNotifications.cancelMessage(context) }
        runCatching { ReplyDrafts.setFailedToken(context, null) }
        restore("chat_read", savedRead)
        restore("chat_mutes", savedMutes)
        restore("reply_drafts", savedDrafts)
        restore("notice_names", savedNames)
    }

    private fun restore(file: String, saved: Map<String, *>) {
        val editor = context.getSharedPreferences(file, 0).edit().clear()
        for ((key, value) in saved) when (value) {
            is String -> editor.putString(key, value)
            is Boolean -> editor.putBoolean(key, value)
            is Int -> editor.putInt(key, value)
            is Long -> editor.putLong(key, value)
            is Float -> editor.putFloat(key, value)
            is Set<*> -> editor.putStringSet(key, value.filterIsInstance<String>().toSet())
        }
        editor.commit()
    }

    private fun await(what: String, seconds: Int = 15, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what" }
            SystemClock.sleep(100)
        }
    }

    /** A saved snapshot covering [covered] (named [names]), under the current owner. Returns its token. */
    private fun seedSnapshot(covered: Map<ChatKey, Set<String>>, names: Map<ChatKey, String>): String {
        val notice = MessageNotice()
        for ((key, ids) in covered) {
            notice.include(key, ids, emptySet())
            notice.includeName(key, names[key])
        }
        assertTrue(read.edit().putString("owner", owner)
            .putString(MessageNotice.PREF, notice.encode()).commit())
        return notice.token
    }

    private fun showNotice(token: String, coveredNames: List<Pair<ChatKey, String>>) {
        val plan = NoticeReply.plan(true, token, false, coveredNames)
        ChatNotifications.post(app, invitation = false, silent = true) { SavedNotice(token, plan) }
        await("the notice is showing") { ChatNotifications.isMessageShowing(context) }
    }

    private fun snapshot(): String? = read.getString(MessageNotice.PREF, null)

    private fun covered(token: String): Map<ChatKey, Set<String>> =
        MessageNotice.covered(snapshot(), token).orEmpty()

    @Test fun a_mutingTheOnlyCoveredChatRemovesTheNoticeAndTheSnapshot() {
        val token = seedSnapshot(mapOf(anna to setOf("am1")), mapOf(anna to "Anna"))
        showNotice(token, listOf(anna to "Anna"))
        assertTrue(center.setMuted(owner, anna, on = true))
        await("the notice is gone") { !ChatNotifications.isMessageShowing(context) }
        assertNull("no covered chat left: the snapshot goes", snapshot())
        assertTrue(MutedChatsStore.isMuted(context, owner, anna))
    }

    @Test fun b_mutingOneOfTwoCoveredChatsLeavesTheOtherUnnamedByTheMutedOne() {
        val token = seedSnapshot(mapOf(anna to setOf("am1"), walkers to setOf("gm1")),
            mapOf(anna to "Anna", walkers to "Walkers"))
        showNotice(token, listOf(anna to "Anna", walkers to "Walkers"))
        assertTrue(center.setMuted(owner, anna, on = true))
        assertEquals("the other chat stays covered, the muted one is out",
            mapOf(walkers to setOf("gm1")), covered(token))
        assertEquals("the muted chat's name leaves with it",
            mapOf(walkers to "Walkers"), MessageNotice.savedNames(snapshot()))
        assertTrue("and the notice is still showing for the rest",
            ChatNotifications.isMessageShowing(context))
    }

    @Test fun c_mutingAChatThatIsNotCoveredChangesNothing() {
        val token = seedSnapshot(mapOf(anna to setOf("am1")), mapOf(anna to "Anna"))
        showNotice(token, listOf(anna to "Anna"))
        val before = snapshot()
        assertTrue(center.setMuted(owner, ravi, on = true))
        assertEquals("the snapshot is untouched", before, snapshot())
        assertEquals(token, MessageNotice.tokenOf(snapshot()))
        assertTrue(ChatNotifications.isMessageShowing(context))
    }

    @Test fun d_aShowingReplyNotSentNoticeIsNeverTouchedButTheSnapshotStillDropsTheChat() {
        val token = seedSnapshot(mapOf(anna to setOf("am1"), walkers to setOf("gm1")),
            mapOf(anna to "Anna", walkers to "Walkers"))
        ChatNotifications.postReplyFailed(context, token, NoticeReply.FailureKind.RETRY)
        assertTrue("Reply not sent is showing", ChatNotifications.failureNoticeShowing(context))
        assertTrue(center.setMuted(owner, anna, on = true))
        assertTrue("the failure notice was not touched",
            ChatNotifications.failureNoticeShowing(context))
        assertTrue(ChatNotifications.isMessageShowing(context))
        assertEquals("underneath it the snapshot no longer covers the muted chat",
            mapOf(walkers to setOf("gm1")), covered(token))
    }

    @Test fun e_aLateReplyWithTheOldTokenIsNotSentAndItsTextIsKept() {
        val token = seedSnapshot(mapOf(anna to setOf("am1")), mapOf(anna to "Anna"))
        showNotice(token, listOf(anna to "Anna"))
        // As when the notice was posted for real: its token is remembered for keeping a late text only.
        assertTrue(ReplyDrafts.addRecent(context, NoticeReply.Recent(token, anna, owner)))
        assertTrue(center.setMuted(owner, anna, on = true))
        await("the notice is gone") { !ChatNotifications.isMessageShowing(context) }
        assertNull(snapshot())
        // A reply typed into the leftover notice arrives late, after the mute took the snapshot away.
        val done = CountDownLatch(1)
        NodeController.replyNotice(context, token, "Late reply text") { done.countDown() }
        assertTrue("the reply attempt finished", done.await(15, TimeUnit.SECONDS))
        assertEquals("not sent, so the text is kept for its chat (and nothing else was sent)",
            listOf("Late reply text"), ReplyDrafts.take(context, owner, anna).map { it.text })
        assertNull("the muted chat was not marked read either",
            read.getString(anna.storageKey, null))
    }

    @Test fun f_arrivalsInAMutedChatPostNothingAndStayOutOfTheNextSnapshot() {
        assertTrue(MutedChatsStore.set(context, owner, anna, on = true))
        val events = JSONArray()
            .put(JSONObject().put("event", "text_received")
                .put("details", JSONObject().put("source", anna.id).put("message_id", "am1")))
            .put(JSONObject().put("event", "text_received")
                .put("details", JSONObject().put("source", ravi.id).put("message_id", "rm1")))
        center.onEvents(owner, events)
        await("the notice for the unmuted chat is showing") { ChatNotifications.isMessageShowing(context) }
        val token = MessageNotice.tokenOf(snapshot()) ?: error("no snapshot saved")
        assertEquals("the muted chat is not covered, named or counted",
            setOf(ravi), covered(token).keys)
        assertTrue(MessageNotice.savedNames(snapshot()).isEmpty())
        // And a burst in the muted chat alone posts nothing at all.
        ChatNotifications.cancelMessage(context)
        await("the notice is gone") { !ChatNotifications.isMessageShowing(context) }
        // On Android 15+ the removal finishes in delayed steps that briefly post a silent update; let them end.
        SystemClock.sleep(2_500)
        center.onEvents(owner, JSONArray().put(JSONObject().put("event", "text_received")
            .put("details", JSONObject().put("source", anna.id).put("message_id", "am1"))))
        SystemClock.sleep(500)
        assertFalse("no notice for the muted chat's message",
            ChatNotifications.isMessageShowing(context))
    }

    @Test fun g_theTestTokenIsOpaque() {
        // Guards the seed helper itself: snapshots here carry a random token, never a chat or message id.
        assertEquals(4, UUID.fromString(MessageNotice().token).version())
    }
}
