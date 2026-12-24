package org.estudely.pathweft

import android.Manifest
import android.app.Application
import android.content.Intent
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.util.Log
import android.view.accessibility.AccessibilityNodeInfo
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.UiDevice
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * A direct Reply typed in the shade, checked in the shade itself (not only in [ChatNotifications.isMessageShowing]):
 * on Android 14 and older SystemUI can keep a notice that got a direct reply visible after the app cancelled it,
 * while `getActiveNotifications` no longer lists it. Disposable emulator only; every preference file touched is
 * restored afterwards. The notice is posted exactly as the app posts a named one-chat notice (MuteNoticeTest):
 * a saved snapshot, a recent-token entry, then [ChatNotifications.post] with the rendered plan.
 *
 * Needs an English-locale emulator: the shade labels driven here ("Reply", "Send",
 * "Clear all notifications.", the notice titles) are matched as English text.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class NoticeShadeTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val app = context.applicationContext as Application
    private val device = UiDevice.getInstance(instrumentation)
    private val read = context.getSharedPreferences("chat_read", 0)
    private val settings = context.getSharedPreferences("node", 0)
    private val names = context.getSharedPreferences("contacts", 0)
    private val folder = File(context.cacheDir, "notice-shade-peer")
    private val owner: String get() = NodeController.publicIdentity.getString("id")

    /** A real second identity (never in reach), saved as the contact "Anna" in the node settings. */
    private val peer by lazy {
        JSONObject(NativeBridge.call(folder.path, "identity", "{}")).getJSONObject("result")
    }
    private val anna: ChatKey get() = ChatKey(peer.getString("id"), false)
    private val berta = ChatKey("d".repeat(64), false)

    private var savedRead: Map<String, *> = emptyMap<String, Any>()
    private var savedDrafts: Map<String, *> = emptyMap<String, Any>()
    private var savedNames: Map<String, *> = emptyMap<String, Any>()
    private var savedSettings: String? = null
    private var savedContactNames: String? = null
    /** True only once [prepare] took the saved snapshots below. JUnit runs [restore] even when [prepare]
     * failed before that, and restoring then would clear preference files it never saved. */
    private var saved = false

    @Before fun prepare() {
        if (Build.VERSION.SDK_INT >= 33) {
            instrumentation.uiAutomation.grantRuntimePermission(context.packageName, Manifest.permission.POST_NOTIFICATIONS)
        }
        Terms.agree(context)
        NodeController.initialize(context)
        stopEverything()
        await("the own identity") { NodeController.publicIdentity.optString("id").length == 64 }
        savedSettings = settings.getString("settings", null)
        savedContactNames = names.getString("names", null)
        savedRead = read.all
        savedDrafts = context.getSharedPreferences("reply_drafts", 0).all
        savedNames = context.getSharedPreferences("notice_names", 0).all
        saved = true
        for (file in listOf("chat_read", "reply_drafts")) {
            context.getSharedPreferences(file, 0).edit().clear().commit()
        }
        ChatNotifications.cancelMessage(context)
        ReplyDrafts.setFailedToken(context, null)
        NoticeNames.set(context, true)
        // The peer identity exists before the node settings name her as a contact.
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().put(peer.getString("public_key"))).put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        assertTrue(names.edit().putString("names", JSONObject().put(peer.getString("id"), "Anna").toString()).commit())
        closeShade()
    }

    @After fun restore() {
        runCatching { closeShade() }
        // Free every outbox place this test queued into (capacity 64, shared with the node's own hellos):
        // without this, repeated runs on one boot fill the outbox and replies start failing for a
        // reason that has nothing to do with the shade. Runs while the network is still up.
        runCatching { forgetQueuedEntries("after") }
        if (!saved) {
            // prepare() failed before taking its snapshots: nothing of the saved state may be touched.
            runCatching { stopEverything() }
            return
        }
        runCatching { ChatNotifications.cancelMessage(context) }
        runCatching { ReplyDrafts.setFailedToken(context, null) }
        stopEverything()
        restore("chat_read", savedRead)
        restore("reply_drafts", savedDrafts)
        restore("notice_names", savedNames)
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
        names.edit().apply { savedContactNames?.let { putString("names", it) } ?: remove("names") }.commit()
        folder.deleteRecursively()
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

    private fun stopEverything() {
        PathweftService.stopForGood(context)
        awaitQuiet("stopped") { !PathweftService.active && !NodeController.running }
    }

    private fun await(what: String, seconds: Int = 15, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what; ${NodeController.lastMessage}" }
            SystemClock.sleep(100)
        }
    }

    private fun awaitQuiet(what: String, condition: () -> Boolean) {
        runCatching { await(what, 10, condition) }
    }

    private fun shell(command: String): String =
        ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand(command))
            .bufferedReader().use { it.readText() }.trim()

    private fun openShade() {
        shell("cmd statusbar expand-notifications")
        SystemClock.sleep(700)
    }

    private fun closeShade() {
        runCatching { shell("cmd statusbar collapse") }
        SystemClock.sleep(400)
    }

    /** Every text/assistant label in the active (shade) window right now, for shade assertions and the log. */
    private fun shadeTexts(): Set<String> {
        val root = runCatching { instrumentation.uiAutomation.rootInActiveWindow }.getOrNull() ?: return emptySet()
        val texts = mutableSetOf<String>()
        val stack = mutableListOf(root)
        while (stack.isNotEmpty()) {
            val node: AccessibilityNodeInfo = stack.removeAt(stack.lastIndex)
            node.text?.toString()?.takeIf { it.isNotBlank() }?.let { texts += it }
            node.contentDescription?.toString()?.takeIf { it.isNotBlank() }?.let { texts += it }
            for (i in node.childCount - 1 downTo 0) node.getChild(i)?.let { stack += it }
        }
        return texts
    }

    private fun shadeShows(text: String): Boolean = shadeTexts().contains(text)

    private fun logShade(tag: String) {
        val active = ChatNotifications.isMessageShowing(context)
        Log.i(TAG, "$tag active=$active texts=${shadeTexts().sorted().joinToString("|").take(900)}")
    }

    /** Trimmed `dumpsys notification` lines about this app's notices, for failure messages only. */
    private fun ourNotificationDump(): String = runCatching {
        shell("dumpsys notification --noredact").lines()
            .filter { "pathweft" in it || "New message" in it || "Reply not sent" in it }
            .take(40).joinToString("\n")
    }.getOrDefault("")

    /** Post the named one-chat notice the way the app does. Returns the snapshot token. */
    private fun postNamedNotice(key: ChatKey, name: String, messageId: String): String {
        val notice = MessageNotice()
        notice.include(key, setOf(messageId), emptySet())
        notice.includeName(key, name)
        assertTrue(read.edit().putString("owner", owner)
            .putString(MessageNotice.PREF, notice.encode()).commit())
        val token = notice.token
        assertTrue(ReplyDrafts.addRecent(app, NoticeReply.Recent(token, key, owner)))
        val plan = NoticeReply.plan(true, token, false, listOf(key to name))
        ChatNotifications.post(app, invitation = false, silent = true) { SavedNotice(token, plan) }
        await("the notice is showing") { ChatNotifications.isMessageShowing(context) }
        return token
    }

    /** The first shade node matching [pred], or null. The shade lives in SystemUI's window, which
     * `UiDevice.findObject` does not search on Android 14, so the reply is driven through the same
     * accessibility tree [shadeTexts] reads. */
    private fun shadeNode(pred: (AccessibilityNodeInfo) -> Boolean): AccessibilityNodeInfo? {
        val root = runCatching { instrumentation.uiAutomation.rootInActiveWindow }.getOrNull() ?: return null
        return findInSubtree(root, pred)
    }

    private fun findInSubtree(root: AccessibilityNodeInfo, pred: (AccessibilityNodeInfo) -> Boolean): AccessibilityNodeInfo? {
        val stack = mutableListOf(root)
        while (stack.isNotEmpty()) {
            val node: AccessibilityNodeInfo = stack.removeAt(stack.lastIndex)
            if (pred(node)) return node
            for (i in node.childCount - 1 downTo 0) node.getChild(i)?.let { stack += it }
        }
        return null
    }

    /** The inline reply editor inside the notice's own row: climb from the title node and search each
     * ancestor's subtree, so an expanded quick-settings panel's search field is never mistaken for it. */
    private fun rowReplyEditor(): AccessibilityNodeInfo? {
        var node = shadeNode { it.text?.toString() == "New message from Anna" } ?: return null
        var level = 0
        while (node != null && level < 12) {
            findInSubtree(node) {
                it.className?.toString()?.endsWith("EditText") == true && it.hintText?.toString() == "Reply"
            }?.let { return it }
            if (level >= 2) {
                findInSubtree(node) { it.className?.toString()?.endsWith("EditText") == true }?.let { return it }
            }
            node = node.parent
            ++level
        }
        return null
    }

    private fun clickShadeNode(node: AccessibilityNodeInfo): Boolean {
        var current: AccessibilityNodeInfo? = node
        while (current != null) {
            if (current.isClickable && current.performAction(AccessibilityNodeInfo.ACTION_CLICK)) return true
            current = current.parent
        }
        return node.performAction(AccessibilityNodeInfo.ACTION_CLICK)
    }

    private fun awaitShadeNode(what: String, pred: (AccessibilityNodeInfo) -> Boolean): AccessibilityNodeInfo {
        val deadline = SystemClock.elapsedRealtime() + 15_000
        while (true) {
            shadeNode(pred)?.let { return it }
            check(SystemClock.elapsedRealtime() < deadline) {
                "Timed out waiting for $what in the shade; texts=${shadeTexts().sorted()}"
            }
            SystemClock.sleep(200)
        }
    }

    /**
     * In the open shade: tap Reply on the notice, type [text] into the inline editor and send it through
     * SystemUI. Returns when the send tap happened; the app-side outcome is awaited by the caller.
     */
    private fun replyInShade(text: String) {
        openShade()
        // Reopening the shade can land on the quick-settings panel (or a still-collapsing shade) where the
        // notice row's actions are not inflated yet, so re-expand until the Reply action really appears.
        val replyDeadline = SystemClock.elapsedRealtime() + 30_000
        var replyNode: AccessibilityNodeInfo? = null
        while (replyNode == null && SystemClock.elapsedRealtime() < replyDeadline) {
            replyNode = shadeNode {
                it.text?.toString() == "Reply" || it.contentDescription?.toString() == "Reply"
            }
            if (replyNode == null) {
                Log.i(TAG, "Reply action not in the shade yet; expanding. texts=${shadeTexts().sorted()}")
                // The panel's Expand toggle inflates the row's actions when SystemUI left the panel
                // with quick settings collapsed after the previous reply (expanded QS shows actions).
                shadeNode { it.contentDescription?.toString() == "Expand" || it.text?.toString() == "Expand" }
                    ?.let { clickShadeNode(it) }
                SystemClock.sleep(400)
                replyNode = shadeNode {
                    it.text?.toString() == "Reply" || it.contentDescription?.toString() == "Reply"
                }
                if (replyNode == null) {
                    closeShade()
                    openShade()
                }
            }
        }
        val reply = replyNode ?: error("No Reply action in the shade; texts=${shadeTexts().sorted()}")
        check(clickShadeNode(reply)) { "The Reply action did not take a click; texts=${shadeTexts().sorted()}" }
        // The inline editor lives in the notice row itself; take it from there (an expanded
        // quick-settings panel has a search EditText that must not be mistaken for it), falling back
        // to the hinted editor in the window if the row search finds none.
        var editorNode = rowReplyEditor()
        val editorDeadline = SystemClock.elapsedRealtime() + 10_000
        while (editorNode == null && SystemClock.elapsedRealtime() < editorDeadline) {
            SystemClock.sleep(200)
            editorNode = rowReplyEditor() ?: shadeNode {
                it.className?.toString()?.endsWith("EditText") == true && it.hintText?.toString() == "Reply"
            }
        }
        val editor = editorNode ?: awaitShadeNode("the inline reply editor") {
            it.className?.toString()?.endsWith("EditText") == true
        }
        Log.i(TAG, "editor hint=${editor.hintText} text=${editor.text}")
        // Type into the editor and verify in a freshly fetched node that the text really landed there
        // (an empty editor reports its "Reply" hint as its text, and a stale node may not take the text).
        var typed = false
        var typeAttempt = 0
        while (typeAttempt < 3 && !typed) {
            ++typeAttempt
            val target = if (typeAttempt == 1) editor else rowReplyEditor() ?: editor
            val args = android.os.Bundle()
            args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text)
            check(target.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)) {
                "The inline editor did not take the typed text; texts=${shadeTexts().sorted()}"
            }
            SystemClock.sleep(250)
            val fresh = rowReplyEditor()
            typed = fresh?.text?.toString() == text
            Log.i(TAG, "typing attempt=$typeAttempt editorText=${fresh?.text} typed=$typed")
        }
        check(typed) { "The typed text never landed in the inline editor; texts=${shadeTexts().sorted()}" }
        logShade("before-send")
        // Tap Send, then confirm through SystemUI that the typed text left the editor (a tap can land
        // on a disabled or covered button in some panel states); tap again while it is still there.
        val tokenBefore = MessageNotice.tokenOf(read.getString(MessageNotice.PREF, null))
        var sendAttempts = 0
        while (sendAttempts < 3) {
            ++sendAttempts
            val send = shadeNode { it.contentDescription?.toString() == "Send" || it.text?.toString() == "Send" }
            if (send != null && clickShadeNode(send)) {
                Log.i(TAG, "send tapped via=button attempt=$sendAttempts")
            } else {
                device.pressEnter()
                Log.i(TAG, "send tapped via=enter attempt=$sendAttempts")
            }
            // Return as soon as the app took the reply (its token is spent), so a caller can act within the
            // 400 ms before the removal update; otherwise look at the editor after 900 ms.
            val sentBy = SystemClock.elapsedRealtime() + 900
            while (SystemClock.elapsedRealtime() < sentBy) {
                if (MessageNotice.tokenOf(read.getString(MessageNotice.PREF, null)) != tokenBefore) return
                SystemClock.sleep(5)
            }
            if (!shadeTexts().contains(text)) break
            // Still showing the text only counts as unsubmitted while the editor or its Send button is:
            // after a real submit the editor is gone and the row shows its sending spinner instead.
            val editorStillThere = shadeNode {
                it.className?.toString()?.endsWith("EditText") == true && it.hintText?.toString() == "Reply"
            } != null || shadeNode { it.contentDescription?.toString() == "Send" } != null
            if (!editorStillThere) break
            Log.i(TAG, "typed text still in the shade after send attempt $sendAttempts; tapping again")
        }
    }

    private fun startNetwork() {
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("the network runs") { NodeController.running && PathweftService.active }
    }

    /** One owner request to the node (like [NodeController.ask]), waited for. */
    private fun awaitReply(command: String, payload: JSONObject = JSONObject()): JSONObject {
        val done = CountDownLatch(1)
        var reply: JSONObject? = null
        NodeController.ask(command, payload) { reply = it; done.countDown() }
        check(done.await(20, TimeUnit.SECONDS)) { "Timed out waiting for the node's $command answer" }
        return reply ?: JSONObject().put("ok", false)
    }

    private fun outboxEntries(): JSONArray =
        awaitReply("outbox").optJSONObject("result")?.optJSONArray("entries") ?: JSONArray()

    /**
     * Cancel and forget every entry in the node's outbox (capacity 64), through the node's own calls:
     * queued entries are cancelled first, then forgotten; in-flight ones are waited on until they settle.
     * Logs how many entries were there. No-op while the network is not running.
     */
    private fun forgetQueuedEntries(tag: String) {
        if (!NodeController.running) return
        val deadline = SystemClock.elapsedRealtime() + 20_000
        var left = -1
        var found = -1
        while (SystemClock.elapsedRealtime() < deadline) {
            val entries = outboxEntries()
            left = entries.length()
            if (found < 0) found = left
            if (left == 0) break
            var progressed = false
            for (i in 0 until entries.length()) {
                val entry = entries.optJSONObject(i) ?: continue
                val id = entry.optString("message_id")
                if (id.isEmpty()) continue
                when (entry.optString("state")) {
                    "queued" -> { awaitReply("cancel", JSONObject().put("message_id", id)); progressed = true }
                    "in_flight" -> {} // settles back to queued between attempts; retry next pass
                    else -> { awaitReply("forget", JSONObject().put("message_id", id)); progressed = true }
                }
            }
            if (!progressed) SystemClock.sleep(300)
        }
        Log.i(TAG, "$tag outbox cleanup: found=$found entries left=$left (capacity 64)")
    }

    /** Poll (shade kept open) until neither the named title nor the generic removal-update title shows,
     * then keep sampling until [sampleUntilMs] after [sinceMs] that neither comes back. Returns the
     * milliseconds from [sinceMs] until both were first gone together. */
    private fun awaitBothTitlesGoneAndStayingGone(sinceMs: Long, sampleUntilMs: Long, tag: String): Long {
        openShade()
        var goneAtMs = -1L
        val deadline = sinceMs + 6_000
        while (SystemClock.elapsedRealtime() < deadline) {
            val annaShown = shadeShows("New message from Anna")
            val genericShown = shadeShows("New message")
            Log.i(TAG, "$tag +${SystemClock.elapsedRealtime() - sinceMs}ms anna=$annaShown generic=$genericShown " +
                "active=${ChatNotifications.isMessageShowing(context)}")
            if (!annaShown && !genericShown) { goneAtMs = SystemClock.elapsedRealtime() - sinceMs; break }
            SystemClock.sleep(150)
        }
        assertTrue("both the replied notice and any removal update left the shade within a few seconds " +
            "(activeNotifications already no longer listed the replied notice). dumpsys:\n${ourNotificationDump()}",
            goneAtMs >= 0)
        Log.i(TAG, "$tag both titles gone at +${goneAtMs}ms")
        while (SystemClock.elapsedRealtime() < sinceMs + sampleUntilMs) {
            assertFalse("the replied notice came back at +${SystemClock.elapsedRealtime() - sinceMs}ms",
                shadeShows("New message from Anna"))
            assertFalse("a removal update came back at +${SystemClock.elapsedRealtime() - sinceMs}ms",
                shadeShows("New message"))
            SystemClock.sleep(150)
        }
        return goneAtMs
    }

    /** One accepted shade reply to Anna: posted, replied in the shade, accepted by the app, and then both
     * titles must be gone from the kept-open shade and stay gone until about 3 s after acceptance. The
     * network must already be running. Returns the both-gone time in ms after acceptance was detected. */
    private fun acceptedReplyLeavesShade(replyText: String, tag: String): Long {
        val token = postNamedNotice(anna, "Anna", "am1")
        openShade()
        await("the named notice is in the shade") { shadeShows("New message from Anna") }
        logShade("$tag posted")
        replyInShade(replyText)
        await("the reply was spent and accepted") {
            MessageNotice.tokenOf(read.getString(MessageNotice.PREF, null)) != token &&
                !ChatNotifications.isMessageShowing(context)
        }
        val acceptedAt = SystemClock.elapsedRealtime()
        val goneAtMs = awaitBothTitlesGoneAndStayingGone(acceptedAt, 3_000, tag)
        assertTrue("nothing was kept as a draft", ReplyDrafts.take(context, owner, anna).isEmpty())
        return goneAtMs
    }

    /**
     * A reply the app accepts (the network runs, the contact is pinned, the queue saves it): the snapshot is
     * spent and no notice is active any more — and the shade, kept open, must stop showing the notice (and
     * any removal update replacing it) within a few seconds and neither may return, also after the shade is
     * closed and reopened.
     */
    @Test fun a_acceptedReplyRemovesTheNoticeFromTheShade() {
        startNetwork()
        acceptedReplyLeavesShade("Shade reply one", "a")
        closeShade()
        SystemClock.sleep(1_000)
        openShade()
        await("the reopened shade panel") {
            shadeTexts().any {
                it == "Clear all notifications." || it == "Collapse" || it == "Manage" ||
                    it == "New message from Anna" || it == "New message" || it == "Pathweft is on"
            }
        }
        assertFalse("still gone after closing and reopening the shade", shadeShows("New message from Anna"))
        assertFalse("no removal update after closing and reopening the shade", shadeShows("New message"))
        logShade("reopened")
    }

    /** A reply that cannot be sent (the network is off): "Reply not sent" stays in the shade. */
    @Test fun b_failedReplyLeavesReplyNotSentInTheShade() {
        val token = postNamedNotice(anna, "Anna", "am1")
        openShade()
        await("the named notice is in the shade") { shadeShows("New message from Anna") }
        replyInShade("Shade reply two")
        await("the failure notice is showing") { ChatNotifications.failureNoticeShowing(context) }
        assertTrue("the snapshot token was spent", MessageNotice.tokenOf(read.getString(MessageNotice.PREF, null)) != token)
        openShade()
        await("Reply not sent is in the shade") { shadeShows("Reply not sent. Open the chat to send it.") }
        SystemClock.sleep(3_000)
        assertTrue("Reply not sent stays while the shade stays open",
            shadeShows("Reply not sent. Open the chat to send it."))
        assertFalse("the original named notice was replaced", shadeShows("New message from Anna"))
        closeShade()
        openShade()
        await("Reply not sent after reopening") { shadeShows("Reply not sent. Open the chat to send it.") }
        logShade("failed-reopened")
        assertEqualsTexts(listOf("Shade reply two"), ReplyDrafts.take(context, owner, anna).map { it.text })
    }

    /** A new message notice posted right after an accepted reply is shown and is not removed by the reply's removal. */
    @Test fun c_newNoticeRightAfterAnAcceptedReplyStays() {
        startNetwork()
        postNamedNotice(anna, "Anna", "am1")
        openShade()
        await("the named notice is in the shade") { shadeShows("New message from Anna") }
        replyInShade("Shade reply three")
        // Post the newer notice as soon as the app-side removal happened (tight poll: the removal's delayed
        // steps must never take the newer alert with them).
        val deadline = SystemClock.elapsedRealtime() + 15_000
        while (ChatNotifications.isMessageShowing(context)) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: the accepted reply never removed the notice" }
            SystemClock.sleep(20)
        }
        postNamedNotice(berta, "Berta", "bm1")
        openShade()
        await("the newer notice is in the shade") { shadeShows("New message from Berta") }
        // Past every delayed removal step (400 ms + 600 ms, a possible second round on API 35+ included).
        SystemClock.sleep(4_000)
        assertTrue("the newer notice is still showing", ChatNotifications.isMessageShowing(context))
        assertTrue("the newer notice is still in the shade", shadeShows("New message from Berta"))
        assertFalse("the replied-to notice did not come back", shadeShows("New message from Anna"))
        logShade("newer-stays")
    }

    /**
     * An accepted reply, then a plain cancel (as opening the chats or tapping Mark as read on the leftover
     * row does) landing just after the reply's own cancel but before its delayed removal update: the row
     * must still leave the shade. Below API 35 the plain cancel may not supersede the pending reply removal.
     */
    @Test fun d_plainCancelJustAfterAnAcceptedReplyStillLeavesTheShade() {
        startNetwork()
        val token = postNamedNotice(anna, "Anna", "am1")
        openShade()
        await("the named notice is in the shade") { shadeShows("New message from Anna") }
        replyInShade("Shade reply plain-cancel")
        // Tight poll for the reply's own cancel to have run (token spent and nothing active any more);
        // the plain cancel below then lands well within the 400 ms before the removal update.
        val acceptedDeadline = SystemClock.elapsedRealtime() + 15_000
        while (MessageNotice.tokenOf(read.getString(MessageNotice.PREF, null)) == token ||
            ChatNotifications.isMessageShowing(context)) {
            check(SystemClock.elapsedRealtime() < acceptedDeadline) { "Timed out: the reply was never accepted" }
            SystemClock.sleep(5)
        }
        val plainAt = SystemClock.elapsedRealtime()
        ChatNotifications.cancelMessage(context)
        Log.i(TAG, "plain cancel issued right after the reply's cancel")
        awaitBothTitlesGoneAndStayingGone(plainAt, 3_500, "d")
        assertTrue("nothing was kept as a draft", ReplyDrafts.take(context, owner, anna).isEmpty())
        logShade("d-done")
    }

    /** Ten accepted shade replies in a row on Android 14: the single forced removal round below API 35
     * must clear the shade every time (the both-gone times are logged for the measurement). */
    @Test fun e_tenAcceptedRepliesInARowEachLeaveTheShade() {
        startNetwork()
        val goneTimes = mutableListOf<Long>()
        for (i in 0 until 10) {
            goneTimes += acceptedReplyLeavesShade("Shade reply ten $i", "e$i")
            // Back to the home screen and the shade closed between replies: after a reply SystemUI
            // can leave the panel in a state where the next row's actions are not inflated.
            device.pressHome()
            closeShade()
            SystemClock.sleep(1_000)
        }
        Log.i(TAG, "ten-replies both-gone times ms=$goneTimes max=${goneTimes.max()}")
    }

    /** A plain removal (no direct reply, as when the chats are opened): gone at once, and nothing replaces it. */
    @Test fun f_plainCancelWithoutReplyLeavesNothingBehind() {
        postNamedNotice(anna, "Anna", "am1")
        openShade()
        await("the named notice is in the shade") { shadeShows("New message from Anna") }
        ChatNotifications.cancelMessage(context)
        await("the notice is no longer active") { !ChatNotifications.isMessageShowing(context) }
        val cancelledAt = SystemClock.elapsedRealtime()
        // The shade row animates out, so allow a short moment for it to leave, then keep sampling:
        // nothing (and no replacement notice) may come back.
        var gone = false
        val deadline = cancelledAt + 3_000
        while (!gone && SystemClock.elapsedRealtime() < deadline) {
            gone = !shadeShows("New message from Anna")
            if (!gone) SystemClock.sleep(100)
        }
        assertTrue("gone from the shade shortly after the cancel; dumpsys:\n${ourNotificationDump()}", gone)
        Log.i(TAG, "plain cancel: left the shade at +${SystemClock.elapsedRealtime() - cancelledAt}ms")
        while (SystemClock.elapsedRealtime() < deadline) {
            assertFalse("the cancelled notice came back at +${SystemClock.elapsedRealtime() - cancelledAt}ms",
                shadeShows("New message from Anna"))
            assertFalse("a replacement notice appeared at +${SystemClock.elapsedRealtime() - cancelledAt}ms",
                shadeShows("New message"))
            SystemClock.sleep(200)
        }
        // Past the delayed-step timings a direct-reply removal would use: still nothing.
        SystemClock.sleep(2_500)
        assertFalse(shadeShows("New message from Anna"))
        assertFalse(shadeShows("New message"))
        logShade("plain-cancel-done")
    }

    /**
     * The node's outbox is full (capacity 64): a shade reply's queue call is refused ("outbox full; forget
     * terminal entries first"), so the reply is not sent — the shade must show "Reply not sent" and the
     * typed text must be kept as a draft for the chat. This is also what repeated runs on one boot hit
     * when nothing frees the places queued replies took.
     */
    @Test fun g_outboxFullReplyIsNotSentShownAndKept() {
        // Five pinned contacts, filled round-robin: one contact alone stops at its own limit (16 waiting),
        // so only spreading reaches the outbox's global capacity (64) — and the shade reply below goes to
        // Anna, who stays under her own limit, so its refusal can only be the global cap.
        val peers = mutableListOf(peer)
        for (i in 1..4) {
            val extraFolder = File(folder, "extra$i")
            extraFolder.mkdirs()
            peers += JSONObject(NativeBridge.call(extraFolder.path, "identity", "{}")).getJSONObject("result")
        }
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray(peers.map { it.getString("public_key") })).put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        startNetwork()
        val before = outboxEntries().length()
        var queued = 0
        var lastReply = JSONObject()
        while (true) {
            val to = peers[queued % peers.size].getString("id")
            lastReply = awaitReply("queue", JSONObject()
                .put("to", to).put("message", "Fill $queued").put("ttl_ms", GroupChat.PERSONAL_TTL_MS))
            if (!lastReply.optBoolean("ok")) break
            ++queued
            check(queued < 300) { "the outbox never filled" }
        }
        val atFull = outboxEntries().length()
        val lastError = lastReply.optString("error")
        Log.i(TAG, "outbox fill: before=$before queuedByTest=$queued atFull=$atFull lastError=$lastError reply=$lastReply")
        assertTrue("the fill ended on the outbox-full refusal (got: $lastReply)", "outbox full" in lastError)
        val token = postNamedNotice(anna, "Anna", "am1")
        openShade()
        await("the named notice is in the shade") { shadeShows("New message from Anna") }
        replyInShade("Outbox full reply")
        await("the failure notice is showing") { ChatNotifications.failureNoticeShowing(context) }
        assertTrue("the snapshot token was spent",
            MessageNotice.tokenOf(read.getString(MessageNotice.PREF, null)) != token)
        openShade()
        await("Reply not sent is in the shade") { shadeShows("Reply not sent. Open the chat to send it.") }
        assertFalse("the original named notice was replaced", shadeShows("New message from Anna"))
        logShade("g-failed")
        assertEqualsTexts(listOf("Outbox full reply"), ReplyDrafts.take(context, owner, anna).map { it.text })
    }

    private fun assertEqualsTexts(expected: List<String>, actual: List<String>) {
        assertTrue("kept texts: expected=$expected actual=$actual", expected == actual)
    }

    private companion object { const val TAG = "NoticeShade" }
}
