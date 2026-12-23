package org.estudely.pathweft

import android.Manifest
import android.app.KeyguardManager
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.Direction
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.UiScrollable
import androidx.test.uiautomator.UiSelector
import androidx.test.uiautomator.Until
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assume
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.io.File
import java.util.UUID
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit

/**
 * E-66 (D-62) on one phone: a group of this phone with two people who are never in reach, Ravi and Anna. Anna is deleted
 * as a contact from her page, so she stays in the group as a member who is not a contact; she is blocked from her row;
 * Ravi is removed by this phone, the admin; then Anna is made an admin by the node and this phone leaves. Every step
 * asks first. With `-e pictures 1` the same scene is photographed in day, night, text 2.0 and 320 dp
 * (`/sdcard/Android/data/<app>/files/pictures/e66-*.png`).
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class GroupActionsUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val nodeSettings = context.getSharedPreferences("node", 0)
    private var savedSettings: String? = null
    private val folder by lazy { File(context.cacheDir, "e66-peers-" + UUID.randomUUID().toString().take(6)) }
    private val pictures by lazy { File(context.getExternalFilesDir(null), "pictures").apply { mkdirs() } }
    private val taking = InstrumentationRegistry.getArguments().getString("pictures") != null

    private data class Peer(val id: String, val key: String)

    @Before fun prepare() {
        savedSettings = nodeSettings.getString("settings", null)
        if (Build.VERSION.SDK_INT >= 33) instrumentation.uiAutomation.grantRuntimePermission(packageName, Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) instrumentation.uiAutomation.grantRuntimePermission(packageName, StartFlow.LOCAL_NETWORK)
        Terms.agree(context)
        NodeController.initialize(context)
        device.wakeUp()
        val keyguard = context.getSystemService(KeyguardManager::class.java)
        if (keyguard.isKeyguardLocked && !keyguard.isDeviceSecure) device.pressMenu()
    }

    @After fun restore() {
        // A test that failed after blocking somebody (a_ blocks Anna) must not leave them blocked for the next
        // class, whose first rows expect nobody blocked. Best effort only: never mask the test's own failure.
        runCatching {
            ContactBlocks.parseBlockedIds(submit("contact_blocks")).forEach { runCatching { unblock(it) } }
        }
        shell("cmd uimode night no")
        shell("settings put system font_scale 1.0")
        shell("wm density reset")
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
        nodeSettings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
        folder.deleteRecursively()
        // The access this test gave its own package as an app, if it stopped before taking it back.
        val testApp = instrumentation.context.packageName
        AppAccess.list(context).filter { it.caller.packageName == testApp }.forEach { AppAccess.revoke(context, it.caller) }
    }

    private fun shell(command: String) = instrumentation.uiAutomation.executeShellCommand(command).close()

    private fun await(what: String, seconds: Int = 20, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000L
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what; ${NodeController.lastMessage}" }
            SystemClock.sleep(100)
        }
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    /** [find], then waited for until it stops moving: the page lays itself out again when the node answers. */
    private fun settled(selector: BySelector, what: String): UiObject2 {
        var bounds = find(selector, what).visibleBounds
        val deadline = SystemClock.elapsedRealtime() + 3000
        while (SystemClock.elapsedRealtime() < deadline) {
            SystemClock.sleep(250)
            val now = device.findObject(selector)?.visibleBounds ?: break
            if (now == bounds) break
            bounds = now
        }
        return find(selector, what)
    }

    /** [settled], and scrolled up from the bottom edge first: a tap there can land on Android's own bar. */
    private fun reachable(selector: BySelector, what: String): UiObject2 {
        var item = settled(selector, what)
        for (step in 0 until 4) {
            if (item.visibleBounds.bottom <= device.displayHeight * 3 / 4) break
            device.findObject(By.scrollable(true))?.scroll(Direction.DOWN, 0.3f) ?: break
            item = settled(selector, what)
        }
        return item
    }

    private fun find(selector: BySelector, what: String): UiObject2 {
        if (!device.wait(Until.hasObject(selector), 4000) && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).flingToBeginning(10)
            for (step in 0 until 12) {
                if (device.hasObject(selector)) break
                UiScrollable(UiSelector().scrollable(true)).scrollForward()
            }
        }
        return device.wait(Until.findObject(selector), 6000) ?: run {
            // What was on the screen, for the report of a failure.
            device.takeScreenshot(File(pictures, "e66-failed.png"))
            device.dumpWindowHierarchy(File(pictures, "e66-failed.xml"))
            error("Missing $what")
        }
    }

    /** Something in a dialog: waited for, never scrolled to (a swipe beside a dialog closes it). */
    private fun inDialog(selector: BySelector, what: String): UiObject2 = device.wait(Until.findObject(selector), 10_000) ?: run {
        device.takeScreenshot(File(pictures, "e66-failed.png"))
        device.dumpWindowHierarchy(File(pictures, "e66-failed.xml"))
        error("Missing $what")
    }

    private fun gone(selector: BySelector, what: String) = assertTrue(what, device.wait(Until.gone(selector), 10_000))

    private fun submit(operation: String, payload: JSONObject = JSONObject()): JSONObject =
        NodeController.submit(operation, payload).get(30, TimeUnit.SECONDS)

    private fun ask(command: String, payload: JSONObject): JSONObject {
        val answer = CompletableFuture<JSONObject>()
        NodeController.ask(command, payload) { answer.complete(it) }
        return answer.get(30, TimeUnit.SECONDS)
    }

    private fun peer(name: String): Peer {
        val made = JSONObject(NativeBridge.call(File(folder, name).path, "identity", "{}")).getJSONObject("result")
        return Peer(made.getString("id"), made.getString("public_key"))
    }

    private fun start() {
        context.startForegroundService(Intent(context, PathweftService::class.java))
        await("network running") { NodeController.running }
    }

    /** The scene: this phone made "Lake trip" and added Ravi and Anna, both its contacts. */
    private fun scene(): Triple<String, Peer, Peer> {
        start()
        // A failed or killed earlier run may have left its groups ("Lake trip", "Lake trip 2", …): they would take the
        // phone's group places, and their open invitations its eight. Forgetting a group closes those.
        val earlier = submit("groups_overview").optJSONObject("result")?.optJSONArray("groups")
        for (index in 0 until (earlier?.length() ?: 0)) {
            val row = earlier!!.getJSONObject(index)
            if (row.optString("name").startsWith("Lake trip")) submit("group_forget", JSONObject().put("group", row.getString("group")))
        }
        val ravi = peer("ravi")
        val anna = peer("anna")
        for ((person, name) in listOf(ravi to "Ravi", anna to "Anna")) {
            assertTrue(submit("add_contact", JSONObject().put("public_key", person.key)).optBoolean("ok"))
            ContactNames.save(context, person.key, name)
        }
        val made = submit("group_create", JSONObject().put("name", "Lake trip").put("channel", AppAccessProtocol.CHAT_CHANNEL))
        assertTrue(made.toString(), made.optBoolean("ok"))
        val group = made.getJSONObject("result").getString("group")
        for ((person, label) in listOf(ravi to "Ravi", anna to "Anna")) {
            val added = ask("group_add", JSONObject().put("group", group).put("contact", person.id).put("label", label))
            assertTrue(added.toString(), added.optBoolean("ok"))
        }
        return Triple(group, ravi, anna)
    }

    private fun openGroup(group: String) {
        context.startActivity(Intent(context, GroupDetailActivity::class.java).putExtra(GroupDetailActivity.EXTRA_GROUP, group)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("group_detail_summary").text("Lake trip"), "group page")
    }

    private fun member(start: String): UiObject2 = find(res("group_member_row").descStartsWith(start), "member $start")

    /** The dialog's confirming button; Android may show its words in capitals, so it is found by its place. */
    private fun yes(label: String) {
        val button = inDialog(By.res("android", "button1"), "button $label")
        assertTrue("${button.text} is not $label", button.text.equals(label, ignoreCase = true))
        button.click()
    }

    private fun no() = inDialog(By.res("android", "button2"), "Cancel").click()

    private fun contacts(): List<String> = (JSONObject(NodeController.settings()).optJSONArray("contacts")
        ?.let { array -> List(array.length()) { array.getString(it) } }).orEmpty()

    private fun picture(name: String) {
        if (!taking) return
        device.waitForIdle()
        SystemClock.sleep(700)
        device.takeScreenshot(File(pictures, "e66-$name.png"))
    }

    private fun moreOf(start: String): UiObject2 {
        settled(res("group_member_row").descStartsWith(start), "member $start")
        return member(start).findObject(res("group_actions_member_more")) ?: error("no menu on $start")
    }

    private fun openPerson(peer: Peer, name: String) {
        context.startActivity(Intent(context, PersonActivity::class.java).putExtra(PersonActivity.EXTRA_CONTACT, peer.id)
            .putExtra(PersonActivity.EXTRA_NAME, name).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("person_screen"), "$name's page")
    }

    /**
     * Invite [name] through the page; the list must not offer [notOffered]. A tap while the page lays itself out again
     * can get lost: then once more.
     */
    private fun inviteAgain(name: String, notOffered: List<String> = emptyList()) {
        val list = By.textStartsWith("$name · ")
        reachable(res("group_invite_contact"), "Invite a person").click()
        if (device.wait(Until.findObject(list), 6000) == null) reachable(res("group_invite_contact"), "Invite a person").click()
        val item = inDialog(list, "$name in the list")
        for (other in notOffered) assertFalse("$other is in the list", device.hasObject(By.textStartsWith("$other · ")))
        item.click()
        yes(context.getString(R.string.group_invite_action))
    }

    /** "Make admin" from a member's row: the menu, then the question; [cancel] answers it with Cancel. */
    private fun makeAdmin(name: String, cancel: Boolean = false) {
        moreOf("$name · ").click()
        inDialog(By.text("Make $name an admin"), "Make admin in the menu").click()
        inDialog(By.textContains("$name could then also remove you"), "the question")
        if (cancel) no() else yes("Make admin")
    }

    private fun blocked(id: String) = ContactBlocks.parseBlockedIds(submit("contact_blocks")).contains(id)

    private fun unblock(id: String) { submit("contact_unblock", JSONObject().put("contact", id)) }

    private fun forget(group: String) {
        submit("group_forget", JSONObject().put("group", group))
    }

    @Test fun a_deleteBlockRemoveInviteAndLeaveEachAskFirst() {
        val (group, ravi, anna) = scene()
        // (4) Deleting needs Pathweft on: with the network stopped nothing happens, and the answer says why.
        PathweftService.stopForGood(context)
        await("network stopped") { !PathweftService.active && !NodeController.running }
        val off = NodeController.deleteContact(anna.id).get(30, TimeUnit.SECONDS)
        assertFalse(off.toString(), off.optBoolean("ok"))
        assertEquals(context.getString(R.string.group_actions_delete_contact_off), off.optString("error"))
        assertTrue(anna.key in contacts())
        start()
        // An app may write to Anna and Ravi (this test's own package stands in for an app).
        val app = installedAppCaller(context, InstrumentationRegistry.getInstrumentation().context.packageName)
        AppAccess.request(context, app)
        AppAccess.approve(context, app, listOf(anna.id, ravi.id))
        // Delete Anna from her page: the menu has it; Cancel keeps her, Delete takes her out of the contacts.
        openPerson(anna, "Anna")
        find(res("person_more"), "menu").click()
        find(res("group_actions_delete_contact"), "Delete contact").click()
        inDialog(By.textStartsWith("Anna leaves your contacts."), "the question")
        no()
        assertTrue(anna.key in contacts())
        find(res("person_more"), "menu").click()
        find(res("group_actions_delete_contact"), "Delete contact").click()
        yes("Delete")
        // The settings change comes before the delete's last steps: wait for all of it. Her name goes with her, and
        // no app keeps access to her.
        fun access() = AppAccess.list(context).single { it.caller.packageName == app.packageName }.contacts.orEmpty()
        await("Anna deleted, her name and her app access too", 60) {
            anna.key !in contacts() && NodeController.running && !ContactNames.read(context).containsKey(anna.key) &&
                access() == listOf(ravi.id)
        }
        assertTrue(ravi.key in contacts())
        AppAccess.revoke(context, app)

        // The group keeps her, now as a member who is not a contact. Ravi is a contact: his row opens his page.
        openGroup(group)
        assertTrue(member("Anna · ").contentDescription, member("Anna · ").contentDescription.contains("Not a contact"))
        member("Ravi").click()
        find(res("person_screen"), "Ravi's page")
        device.pressBack()

        // (3) Block Anna from her row: it asks first and says what happens.
        moreOf("Anna · ").click()
        inDialog(By.text("Block Anna"), "Block in the menu").click()
        inDialog(By.textContains("Anna is not told and stays in the group"), "the question")
        no()
        assertFalse(blocked(anna.id))
        moreOf("Anna · ").click()
        inDialog(By.text("Block Anna"), "Block in the menu").click()
        yes("Block")
        await("Anna blocked") { blocked(anna.id) }
        await("her row says it") { member("Anna · ").contentDescription.contains("Their messages are hidden here") }
        // Blocked people names her by her name in the group.
        assertEquals("Anna", GroupActionsNames.known[anna.id])

        // (2) Remove Anna, who is no contact any more: the question says this phone cannot tell her, and who can (E-70).
        moreOf("Anna · ").click()
        inDialog(By.text("Remove Anna from the group"), "Remove in the menu").click()
        inDialog(By.textContains("Anna is not your contact, so your phone cannot tell them. A member who is their contact passes it on"), "the question")
        no()
        // Remove Ravi, a contact: an admin can, and it asks first.
        moreOf("Ravi").click()
        inDialog(By.text("Remove Ravi from the group"), "Remove in the menu").click()
        inDialog(By.text("Remove Ravi from Lake trip?"), "the question")
        inDialog(By.textStartsWith("Ravi and everyone else in the group see that you removed them."), "what happens")
        yes("Remove")
        gone(res("group_member_row").descStartsWith("Ravi"), "Ravi's row is gone")

        // (5) Ravi invited again: he has no direct link and no internet connection, and the group has room, so with
        // internet groups on the waiting invitation says to meet nearby, then how to reach him from afar.
        inviteAgain("Ravi")
        find(res("group_invite_status").text("Your invitation to Ravi waits until your phone and Ravi’s phone meet nearby.\n\n" +
            "If Ravi is far away, connect with them over the internet (Add a person → We’re far apart). " +
            "The invitation then goes through internet relays."), "the waiting invitation")

        // (1) The only admin cannot leave, and is told why and how.
        reachable(res("group_actions_leave"), "Leave group").click()
        inDialog(By.text("You can’t leave yet"), "why not")
        inDialog(By.textContains("Make another member an admin first"), "how")
        inDialog(By.res("android", "button1"), "OK").click()
        // Make Anna an admin from her row: it asks first and says what an admin can do; Cancel changes nothing.
        makeAdmin("Anna", cancel = true)
        assertFalse(member("Anna · ").contentDescription.contains("Admin"))
        makeAdmin("Anna")
        await("Anna an admin on the page") { member("Anna · ").contentDescription.contains("Admin") }
        // An admin is not made an admin again.
        moreOf("Anna · ").click()
        inDialog(By.text("Remove Anna from the group"), "the menu")
        assertFalse(device.hasObject(By.text("Make Anna an admin")))
        no()
        // With Anna an admin too, leaving asks first, and then the page says what is true.
        reachable(res("group_actions_leave"), "Leave group").click()
        inDialog(By.text("Leave Lake trip?"), "the question")
        no()
        assertTrue(ask("group_reach", JSONObject().put("group", group)).optBoolean("ok"))
        reachable(res("group_actions_leave"), "Leave group").click()
        yes("Leave")
        await("left") { !ask("group_reach", JSONObject().put("group", group)).optBoolean("ok") }
        find(By.textStartsWith("You are no longer in this group."), "the page says so")
        gone(res("group_actions_leave"), "no Leave any more")
        assertFalse(device.hasObject(res("group_invite_contact")))
        // The chat stays, to read, and cannot be written in.
        reachable(res("group_chat_open"), "Open chat").click()
        find(By.textStartsWith("You are no longer in this group. You can read"), "the chat says so")
        assertFalse(find(res("group_chat_input"), "text field").isEnabled)
        assertFalse("somebody else is the one member left", device.hasObject(By.textStartsWith("You are the only member")))
        device.pressBack()
        // Chats keeps it, without dots, and says so.
        context.startActivity(Intent(context, InboxActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        await("the row says it") {
            device.findObject(res("inbox_row").descStartsWith("Lake trip"))?.contentDescription?.contains("not a member") == true
        }
        // Forgetting is still possible, and it leaves Chats.
        openGroup(group)
        reachable(res("group_forget"), "Forget").click()
        yes(context.getString(R.string.group_forget_action))
        await("forgotten") {
            submit("groups_overview").getJSONObject("result").getJSONArray("groups").let { rows ->
                (0 until rows.length()).none { rows.getJSONObject(it).getString("group") == group }
            }
        }
        unblock(anna.id)
        await("the kept name goes with the block") { anna.id !in GroupActionsNames.known }
    }

    /**
     * E-66 review (T3): a delete that a stop of the app cut short after its settings change is finished when the
     * network starts again, and one whose contact is still in the settings is dropped. A delete whose restart fails
     * keeps the contact: only its first steps are done.
     */
    @Test fun c_aCutShortDeleteIsFinishedAtTheNextStartAndAFailedOneKeepsTheContact() {
        val (group, ravi, anna) = scene()
        forget(group)
        val app = installedAppCaller(context, instrumentation.context.packageName)
        AppAccess.request(context, app)
        AppAccess.approve(context, app, listOf(anna.id, ravi.id))
        fun access() = AppAccess.list(context).single { it.caller.packageName == app.packageName }.contacts.orEmpty()
        val deletions = GroupActionsDeletions(groupActionsStore(context))

        // Cut short: Anna's delete was saved and her key left the settings, and then the app stopped. Ravi's saved
        // delete never got to the settings change.
        assertTrue(deletions.begin(anna.id, anna.key) && deletions.begin(ravi.id, ravi.key))
        val without = GroupActionsModel.settingsWithoutContact(JSONObject(NodeController.settings()), anna.key, anna.id)
        assertTrue(submit("configure", without).optBoolean("ok"))
        assertTrue(anna.key !in contacts() && ContactNames.read(context).containsKey(anna.key) && anna.id in access())
        PathweftService.stopForGood(context)
        await("network stopped") { !PathweftService.active && !NodeController.running }
        start()
        await("Anna's delete finished at the start") {
            deletions.pending().isEmpty() && !ContactNames.read(context).containsKey(anna.key) && access() == listOf(ravi.id)
        }
        assertEquals("Ravi's saved delete is dropped, and he stays", "Ravi", ContactNames.read(context)[ravi.key])
        assertTrue(ravi.key in contacts())

        // A failed restart: the start without Ravi cannot take the port in the settings, nor can the old settings,
        // so the network stays off. Ravi stays a contact with his name and his app access; nothing is left saved.
        java.net.ServerSocket().use { taken ->
            taken.bind(java.net.InetSocketAddress("127.0.0.1", 0))
            nodeSettings.edit().putString("settings",
                JSONObject(NodeController.settings()).put("listen", "127.0.0.1:${taken.localPort}").toString()).commit()
            val failed = NodeController.deleteContact(ravi.id).get(60, TimeUnit.SECONDS)
            assertFalse(failed.toString(), failed.optBoolean("ok"))
        }
        assertTrue(ravi.key in contacts())
        assertEquals("Ravi", ContactNames.read(context)[ravi.key])
        assertEquals(listOf(ravi.id), access())
        assertTrue(deletions.pending().isEmpty())
        AppAccess.revoke(context, app)
    }

    /**
     * E-74: invitations to several people wait in one group at once. Each has its own line, a person already invited is
     * not offered again, and with four waiting Invite says why it cannot invite more instead of failing. With the
     * phone's eight waiting (two groups of four), a third group says so too.
     */
    @Test fun d_severalInvitationsWaitInOneGroup() {
        val (group, _, _) = scene()
        val people = listOf("Mira", "Omar", "Lena", "Kai").associateWith { name -> peer(name.lowercase()) }
        // Zoe is never invited: a picker that opened would list her.
        for ((name, person) in people + ("Zoe" to peer("zoe"))) {
            assertTrue(submit("add_contact", JSONObject().put("public_key", person.key)).optBoolean("ok"))
            ContactNames.save(context, person.key, name)
        }
        fun waiting(group: String): Int = submit("group_detail", JSONObject().put("group", group)).getJSONObject("result")
            .getJSONObject("show").getJSONArray("invitations").let { rows ->
                (0 until rows.length()).map(rows::getJSONObject)
                    .count { it.optBoolean("outbound") && it.optString("phase") in GroupsUse.WAITING_PHASES }
            }
        // Nobody here has a direct link or an internet connection, and both groups stay within the internet lane's
        // eight, so each line is the meet-nearby sentence plus the far-away hint (internet groups on).
        fun line(name: String) = find(res("group_invite_status").text("Your invitation to $name waits until your phone and $name’s phone meet nearby.\n\n" +
            "If $name is far away, connect with them over the internet (Add a person → We’re far apart). " +
            "The invitation then goes through internet relays."), "the invitation to $name")
        fun invite(group: String, person: Peer) = assertTrue(NodeController.submitChat(JSONObject().put("command", "group_add")
            .put("group", group).put("contact", person.id)) {}.get(30, TimeUnit.SECONDS).optBoolean("ok"))
        fun made(name: String) = submit("group_create", JSONObject().put("name", name).put("channel", AppAccessProtocol.CHAT_CHANNEL))
            .getJSONObject("result").getString("group")
        val more = mutableListOf<String>()
        try {
            openGroup(group)
            // Two through the page: each has its line, Invite stays, and Mira is not offered again; Ravi and Anna are members.
            inviteAgain("Mira", notOffered = listOf("Ravi", "Anna"))
            line("Mira")
            inviteAgain("Omar", notOffered = listOf("Mira", "Ravi", "Anna"))
            line("Omar")
            line("Mira")
            inviteAgain("Lena", notOffered = listOf("Mira", "Omar"))
            // The fourth as an app would send it; the page, opened again, lists all four.
            invite(group, people.getValue("Kai"))
            openGroup(group)
            for (name in people.keys) line(name)
            // Four wait: Invite says why it cannot invite more, and sends nothing.
            reachable(res("group_invite_contact"), "Invite a person").click()
            inDialog(By.text("You can’t invite more yet"), "why not")
            inDialog(By.textStartsWith("Waiting invitations in this group: 4 of 4"), "the group's limit")
            inDialog(By.res("android", "button1"), "OK").click()
            assertFalse("no list of contacts", device.hasObject(By.textStartsWith("Zoe · ")))
            assertEquals("nothing was sent", 4, waiting(group))
            // A second group: Mira, invited to the first, is offered here. Its four make the phone's eight.
            more += made("Lake trip 2")
            context.startActivity(Intent(context, GroupDetailActivity::class.java).putExtra(GroupDetailActivity.EXTRA_GROUP, more[0])
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
            find(res("group_detail_summary").text("Lake trip 2"), "the second group's page")
            reachable(res("group_invite_contact"), "Invite a person").click()
            inDialog(By.textStartsWith("Mira · "), "Mira in the second group's list")
            no()
            for (person in people.values) invite(more[0], person)
            more += made("Lake trip 3")
            context.startActivity(Intent(context, GroupDetailActivity::class.java).putExtra(GroupDetailActivity.EXTRA_GROUP, more[1])
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
            find(res("group_detail_summary").text("Lake trip 3"), "the third group's page")
            reachable(res("group_invite_contact"), "Invite a person").click()
            inDialog(By.textStartsWith("Waiting invitations on this phone: 8 of 8"), "the phone's limit")
            inDialog(By.res("android", "button1"), "OK").click()
            // Invitations of the other groups have no line here.
            assertFalse(device.hasObject(res("group_invite_status")))
        } finally {
            // Forget closes the invitations this phone sent for a group.
            (more + group).forEach(::forget)
        }
    }

    /** The pictures of every new row and question, for the report. Only with `-e pictures 1`. */
    @Test fun b_pictures() {
        Assume.assumeTrue("only when asked", taking)
        val width = context.resources.displayMetrics.widthPixels
        for ((look, setup) in listOf(
            "320dp-font-2.0" to { shell("cmd uimode night no"); shell("settings put system font_scale 2.0"); shell("wm density ${width * 160 / 320}") },
            "light" to { shell("settings put system font_scale 1.0"); shell("wm density reset"); shell("cmd uimode night no") },
            "dark" to { shell("cmd uimode night yes") },
        )) {
            setup()
            SystemClock.sleep(2000)
            shots(look)
        }
    }

    private fun shots(look: String) {
        val (group, ravi, anna) = scene()
        // Deleting a contact, from Ravi's page: the menu and the question.
        openPerson(ravi, "Ravi")
        find(res("person_more"), "menu").click()
        picture("person-menu-$look")
        find(res("group_actions_delete_contact"), "Delete contact").click()
        picture("delete-contact-$look")
        no()
        assertTrue(NodeController.deleteContact(anna.id).get(60, TimeUnit.SECONDS).optBoolean("ok"))
        openGroup(group)
        member("Anna · ")
        picture("members-$look")
        moreOf("Anna · ").click()
        picture("member-menu-$look")
        inDialog(By.text("Block Anna"), "Block").click()
        picture("block-$look")
        yes("Block")
        await("blocked") { member("Anna · ").contentDescription.contains("Their messages are hidden here") }
        picture("members-blocked-$look")
        moreOf("Anna · ").click()
        inDialog(By.text("Unblock Anna"), "Unblock").click()
        picture("unblock-$look")
        no()
        moreOf("Anna · ").click()
        inDialog(By.text("Remove Anna from the group"), "Remove").click()
        picture("remove-not-contact-$look")
        no()
        moreOf("Ravi").click()
        inDialog(By.text("Remove Ravi from the group"), "Remove").click()
        picture("remove-$look")
        yes("Remove")
        gone(res("group_member_row").descStartsWith("Ravi"), "Ravi's row is gone")
        inviteAgain("Ravi")
        find(res("group_invite_status").text("Your invitation to Ravi waits until your phone and Ravi’s phone meet nearby.\n\n" +
            "If Ravi is far away, connect with them over the internet (Add a person → We’re far apart). " +
            "The invitation then goes through internet relays."), "the waiting invitation")
        picture("invite-waits-$look")
        reachable(res("group_actions_leave"), "Leave group").click()
        picture("only-admin-$look")
        inDialog(By.res("android", "button1"), "OK").click()
        moreOf("Anna · ").click()
        inDialog(By.text("Make Anna an admin"), "Make admin").click()
        picture("promote-$look")
        yes("Make admin")
        await("Anna an admin") { member("Anna · ").contentDescription.contains("Admin") }
        reachable(res("group_actions_leave"), "Leave group").click()
        picture("leave-$look")
        yes("Leave")
        find(By.textStartsWith("You are no longer in this group."), "the page says so")
        if (device.hasObject(By.scrollable(true))) UiScrollable(UiSelector().scrollable(true)).flingToBeginning(10)
        picture("left-$look")
        reachable(res("group_chat_open"), "Open chat").click()
        find(By.textStartsWith("You are no longer in this group. You can read"), "the chat says so")
        picture("chat-left-$look")
        context.startActivity(Intent(context, InboxActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        await("the row says it") {
            device.findObject(res("inbox_row").descStartsWith("Lake trip"))?.contentDescription?.contains("not a member") == true
        }
        picture("chats-left-$look")
        context.startActivity(Intent(context, ContactsActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.textStartsWith("Anna"), "Anna under Blocked")
        if (device.hasObject(By.scrollable(true))) UiScrollable(UiSelector().scrollable(true)).flingToEnd(10)
        picture("blocked-people-$look")
        // Her own page names her with the start of her ID: she is no contact, and the name is the one from the group.
        openPerson(anna, "Anna")
        find(By.textStartsWith("Anna · "), "her name with the start of her ID")
        picture("blocked-person-$look")
        forget(group)
        unblock(anna.id)
        submit("personal_forget", JSONObject().put("contact", ravi.id))
        NodeController.deleteContact(ravi.id).get(60, TimeUnit.SECONDS)
    }
}
