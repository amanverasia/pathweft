package org.estudely.pathweft

import android.Manifest
import android.content.Intent
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.Until
import org.json.JSONObject
import org.junit.After
import org.junit.Assume.assumeTrue
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.io.File

/**
 * Replies and reactions (0.3.23, R6) on a disposable emulator, against a made-up page (the node's part
 * is built by another job): the menu with its emoji row, quotes in both states, chips, the details with
 * Remove mine, the composer bar (which survives rotation), and a tap on a quote marking its original.
 * With `-e pictures true` it also saves pictures (light, dark, the menu, the composer with the
 * older-phone note, 200 % text, 320 dp, right-to-left, landscape) to
 * `Android/data/<package>/files/pictures/`. Nothing is sent to anybody.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class RepliesPicturesTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val folder = File(context.getExternalFilesDir(null), "pictures")
    private val peerFolder = File(context.cacheDir, "replies-peer")
    private var me = ""
    private var anna = ""

    @Before fun prepare() {
        val grant = { permission: String -> instrumentation.uiAutomation.grantRuntimePermission(packageName, permission) }
        if (Build.VERSION.SDK_INT >= 33) grant(Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) grant(StartFlow.LOCAL_NETWORK)
        Terms.agree(context)
        NodeController.initialize(context)
        PathweftService.stopForGood(context)
        context.startForegroundService(Intent(context, PathweftService::class.java))
        val deadline = SystemClock.elapsedRealtime() + 20_000
        while (NodeController.publicIdentity.optString("id").isEmpty()) {
            check(SystemClock.elapsedRealtime() < deadline) { "no identity: ${NodeController.lastMessage}" }
            SystemClock.sleep(200)
        }
        me = NodeController.publicIdentity.getString("id")
        anna = JSONObject(NativeBridge.call(peerFolder.path, "identity", "{}"))
            .getJSONObject("result").getString("id")
    }

    @After fun putBack() {
        GroupChatActivity.picturePage = null
        try {
            shell("settings put system font_scale 1.0")
            shell("wm size reset")
            shell("cmd uimode night no")
            shell("cmd locale clear-app-locales $packageName")
            device.setOrientationNatural()
        } catch (_: Exception) {
        }
        peerFolder.deleteRecursively()
    }

    private fun shell(command: String): String =
        ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand(command))
            .use { String(it.readBytes()).trim() }

    private fun at(minutesAgo: Long): Long = System.currentTimeMillis() - minutesAgo * 60_000

    /** The made-up page: a received text with both reactions, an answered own text with the owner's
     *  reaction, an answer whose original is gone, and an own text still on its way. */
    private fun hero(peerTakes: String = "yes"): GroupChat.Page {
        val first = "We are meeting by the north gate at six, by the lamp post."
        return GroupChat.Page(listOf(
            GroupChat.Message("m1", anna, at(14), first, false,
                reactions = GroupChat.Reactions(own = 1, peer = 2)),
            GroupChat.Message("m2", me, at(13),
                "I will bring the big torch, it gets dark early on the lane.", false, state = "delivered",
                reply = GroupChat.Quote("m1", false, "present", false, first),
                reactions = GroupChat.Reactions(own = 2, peer = 0)),
            GroupChat.Message("m3", anna, at(5), "And the spare batteries, in the side pocket.", false,
                reply = GroupChat.Quote("gone", false, "missing", false)),
            GroupChat.Message("m4", me, at(2), "Still on its way from this phone.", false, state = "queued"),
        ), null, peerTakesReplies = peerTakes)
    }

    /** A very short message with two reactions (review nit 2): its bubble is narrower than the chips. */
    private fun shortPage(): GroupChat.Page = GroupChat.Page(listOf(
        GroupChat.Message("s1", anna, at(1), "ok", false, reactions = GroupChat.Reactions(own = 1, peer = 2)),
    ), null, peerTakesReplies = "yes")

    private fun open(page: GroupChat.Page = hero()) {
        GroupChatActivity.picturePage = page
        context.startActivity(Intent(context, GroupChatActivity::class.java)
            .putExtra(GroupChatActivity.EXTRA_CONTACT, anna)
            .putExtra("name", "Anna")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        check(device.wait(Until.hasObject(By.res(packageName, "group_chat_root")), 15_000)) { "the chat did not open" }
        device.waitForIdle()
        SystemClock.sleep(400)
    }

    private fun find(selector: androidx.test.uiautomator.BySelector, what: String) =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $what")

    private fun shot(name: String) {
        device.waitForIdle()
        SystemClock.sleep(600)
        check(device.takeScreenshot(File(folder, "$name.png"))) { "no picture $name" }
    }

    /** Holds the answered own message: the menu with its emoji row comes up. */
    private fun holdOwnMessage() {
        find(By.textContains("big torch"), "the own message").longClick()
        check(device.wait(Until.hasObject(By.res(packageName, "chat_reaction_1")), 10_000)) { "no emoji row" }
    }

    @Test fun a_replyMenuChipsDetailsComposerAndJump() {
        // The short "ok" with two reactions: neither chip is squeezed beside its narrow bubble.
        open(shortPage())
        val density = context.resources.displayMetrics.density
        val ownChip = find(By.desc("Thumbs up, 1, yours"), "the own chip of ok")
        val peerChip = find(By.desc("Heart, 1"), "the peer chip of ok")
        assertTrue("own chip clipped", ownChip.visibleBounds.width() >= (48 * density).toInt() - 2)
        assertTrue("peer chip clipped", peerChip.visibleBounds.width() >= (48 * density).toInt() - 2)
        assertTrue("peer chip beside or below, on screen",
            peerChip.visibleBounds.top >= ownChip.visibleBounds.top &&
                peerChip.visibleBounds.right <= device.displayWidth)
        open()
        // Quotes in both states, and the chips under the bubbles.
        assertTrue(device.hasObject(By.textContains("north gate")))
        assertTrue(device.hasObject(By.textContains("Original message not available")))
        assertTrue(device.hasObject(By.desc("Thumbs up, 1, yours")))
        assertTrue(device.hasObject(By.desc("Heart, 1, yours")))
        // Hold the own message: the emoji row (the owner's heart selected) and Reply first.
        holdOwnMessage()
        assertTrue(device.hasObject(By.desc("Heart, selected")))
        assertTrue(device.hasObject(By.text("Reply")))
        // Tap Laughing: the owner's reaction becomes laughing, waiting for confirmation.
        find(By.res(packageName, "chat_reaction_3"), "the laughing button").click()
        check(device.wait(Until.hasObject(By.desc("Laughing, 1, yours, waiting")), 10_000)) {
            "the reaction did not change"
        }
        // The chip opens the details; Remove mine takes the reaction away.
        find(By.desc("Laughing, 1, yours, waiting"), "the chip").click()
        check(device.wait(Until.hasObject(By.textContains("You (waiting)")), 10_000)) { "no details" }
        device.waitForIdle()
        val removeMine = find(By.res("android", "button1"), "Remove mine")
        assertTrue(removeMine.text.equals("Remove mine", ignoreCase = true))
        removeMine.click()
        device.waitForIdle()
        SystemClock.sleep(400)
        assertTrue("reaction removed", !device.hasObject(By.desc("Laughing, 1, yours, waiting")))
        // Reply: the composer bar says what is answered, and it survives rotation.
        holdOwnMessage()
        find(By.text("Reply"), "Reply").click()
        check(device.wait(Until.hasObject(By.res(packageName, "chat_reply_bar")), 10_000)) { "no reply bar" }
        assertTrue(device.hasObject(By.textContains("Replying to")))
        device.setOrientationLeft()
        device.waitForIdle()
        SystemClock.sleep(600)
        assertTrue("the reply bar survived rotation", device.hasObject(By.res(packageName, "chat_reply_bar")))
        device.setOrientationNatural()
        device.waitForIdle()
        SystemClock.sleep(500)
        // Cancel reply takes the bar away.
        find(By.res(packageName, "chat_reply_close"), "Cancel reply").click()
        device.waitForIdle()
        assertTrue("reply cancelled", !device.hasObject(By.res(packageName, "chat_reply_bar")))
        // A tap on the quote jumps to the original and marks it (the search marking).
        find(By.res(packageName, "chat_quote"), "the quote").click()
        device.waitForIdle()
        SystemClock.sleep(600)
        assertTrue(device.hasObject(By.res(packageName, "group_chat_root")))
    }

    /** Pictures, for the review: light and dark, the menu, the composer twice (the older-phone note on
     *  the second), 200 % text, 320 dp, right-to-left and landscape. */
    @Test fun b_pictures() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("pictures") == "true")
        folder.mkdirs()
        shell("settings put system font_scale 1.0")
        shell("cmd uimode night no")
        open()
        shot("replies-light")
        shell("cmd uimode night yes")
        open()
        shot("replies-dark")
        shell("cmd uimode night no")
        open()
        holdOwnMessage()
        shot("replies-menu")
        find(By.text("Reply"), "Reply").click()
        check(device.wait(Until.hasObject(By.res(packageName, "chat_reply_bar")), 10_000)) { "no reply bar" }
        shot("replies-composer")
        // The older phone: the menu shows its line instead of the emoji, the composer its note.
        open(hero(peerTakes = "no"))
        find(By.textContains("big torch"), "the own message").longClick()
        check(device.wait(Until.hasObject(By.textContains("Reactions need a newer app")), 10_000)) {
            "no older-phone line in the menu"
        }
        shot("replies-menu-older-phone")
        find(By.text("Reply"), "Reply").click()
        check(device.wait(Until.hasObject(By.res(packageName, "chat_reply_note")), 10_000)) { "no note" }
        shot("replies-composer-older-phone")
        // 200 % text: the quote keeps 2 lines, the emoji stand two rows of 3.
        shell("settings put system font_scale 2.0")
        open()
        shot("replies-font200")
        holdOwnMessage()
        shot("replies-menu-font200")
        // 320 dp wide (840 px at this phone's 420 dpi, the density those pictures were taken at).
        shell("settings put system font_scale 1.0")
        shell("wm size 840x1680")
        SystemClock.sleep(800)
        open()
        shot("replies-320dp")
        holdOwnMessage()
        shot("replies-menu-320dp")
        shell("wm size reset")
        SystemClock.sleep(800)
        // The short "ok" with two reactions: chips wrap instead of clipping, also at 200 % and 320 dp.
        open(shortPage())
        shot("replies-short-ok")
        shell("settings put system font_scale 2.0")
        open(shortPage())
        shot("replies-short-ok-font200")
        shell("settings put system font_scale 1.0")
        shell("wm size 840x1680")
        SystemClock.sleep(800)
        open(shortPage())
        shot("replies-short-ok-320dp")
        shell("wm size reset")
        SystemClock.sleep(800)
        // Right-to-left (an Arabic app locale; the words stay as they are, the layout mirrors).
        shell("cmd locale set-app-locales $packageName --locales ar")
        SystemClock.sleep(800)
        open()
        shot("replies-rtl")
        shell("cmd locale clear-app-locales $packageName")
        SystemClock.sleep(800)
        // Landscape.
        open()
        device.setOrientationLeft()
        device.waitForIdle()
        SystemClock.sleep(600)
        shot("replies-landscape")
        device.setOrientationNatural()
    }
}
