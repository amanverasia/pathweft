package org.estudely.pathweft

import android.Manifest
import android.content.Intent
import android.os.Build
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.UiScrollable
import androidx.test.uiautomator.UiSelector
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.util.concurrent.TimeUnit

/**
 * The page of one person and the list of people on a disposable emulator: what the page shows, Write, the safety
 * code, block and unblock, the menu with Rename, Mailbox drop-off and Report, and the strict choice of a running node.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class PersonUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val settings = context.getSharedPreferences("node", 0)
    private val names = context.getSharedPreferences("contacts", 0)
    private var savedSettings: String? = null
    private var savedNames: String? = null

    @Before fun prepare() {
        savedSettings = settings.getString("settings", null)
        savedNames = names.getString("names", null)
        val grant = { permission: String -> instrumentation.uiAutomation.grantRuntimePermission(packageName, permission) }
        if (Build.VERSION.SDK_INT >= 33) grant(Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) grant(StartFlow.LOCAL_NETWORK)
        if (Build.VERSION.SDK_INT >= 31) listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN).forEach(grant)
        stopEverything()
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().put(KEY)).put("routes", JSONArray())
        assertTrue(settings.edit().putString("settings", json.toString()).commit())
        assertTrue(names.edit().putString("names", JSONObject().put(KEY, "Anna").toString()).commit())
        Terms.agree(context)
        Guide.markSeen(context)
        unblock()
    }

    @After fun restore() {
        stopEverything()
        unblock()
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
        names.edit().apply { savedNames?.let { putString("names", it) } ?: remove("names") }.commit()
    }

    private fun stopEverything() {
        PathweftService.stopForGood(context)
        await("stopped") { !PathweftService.active && !NodeController.running }
    }

    /** Blocking works while the network is off, so a test that failed half-way leaves nobody blocked. */
    private fun unblock() {
        NodeController.initialize(context)
        NodeController.submit("contact_unblock", JSONObject().put("contact", ID)).get(10, TimeUnit.SECONDS)
    }

    private fun blocked(): Boolean =
        ContactBlocks.parseBlockedIds(NodeController.submit("contact_blocks").get(10, TimeUnit.SECONDS)).contains(ID)

    private fun await(what: String, seconds: Int = 15, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + seconds * 1000
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { "Timed out: $what; ${NodeController.lastMessage}" }
            SystemClock.sleep(100)
        }
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun find(selector: BySelector, what: String): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $what")

    /** Something further down the page: scroll until it is on the screen. */
    private fun below(name: String, what: String): UiObject2 {
        if (!device.wait(Until.hasObject(res(name)), 2000) && device.hasObject(By.scrollable(true))) {
            UiScrollable(UiSelector().scrollable(true)).scrollIntoView(UiSelector().resourceId("$packageName:id/$name"))
        }
        return find(res(name), what)
    }

    /** From the Network screen, as the owner goes. */
    private fun openFromNetwork(running: Boolean = false) {
        context.startActivity(Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("network_switch"), "the switch")
        if (running) {
            find(res("network_switch"), "the switch").click()
            await("the network runs") { NodeController.running }
        }
        find(By.descStartsWith("Anna, "), "Anna's row").click()
        find(res("person_screen"), "the page of the person")
    }

    @Test fun a_thePageShowsWhatIsKnownWhileTheNetworkIsOff() {
        openFromNetwork()
        assertEquals("Anna", find(res("person_title"), "the name").text)
        find(By.text("Pathweft is off"), "the state of the path")
        find(By.text("Messages wait on this phone."), "what happens to messages")
        assertEquals("Write to Anna", find(res("person_write"), "Write").contentDescription)
        // The 30 digits that the other phone shows too, read out digit by digit.
        val code = NodeController.submit("verification_code", JSONObject().put("peer", KEY)).get(10, TimeUnit.SECONDS)
            .getJSONObject("result").getString("code")
        val spoken = code.split(" ").joinToString(", ") { it.toList().joinToString(" ") }
        below("person_code", "the safety code")
        // The row is there before the code is: wait until it was read.
        val shown = find(res("person_code").descStartsWith("Safety code: "), "the safety code, read").contentDescription
        assertTrue(shown, shown.startsWith("Safety code: $spoken."))
        assertTrue(below("person_keys", "the keys").contentDescription.startsWith("Encryption. Keys change as you write"))
        assertEquals("Apps that may reach Anna. Chat", below("person_apps", "the apps").contentDescription)
        assertEquals("Block Anna", below("person_block", "Block").text)
    }

    @Test fun b_writeOpensTheChatAndBackComesBack() {
        openFromNetwork()
        find(res("person_write"), "Write").click()
        find(res("group_chat_root"), "the chat")
        device.pressBack()
        find(res("person_screen"), "the page again")
    }

    @Test fun c_aTapNeverBlocksAndBlockingAsksFirst() {
        openFromNetwork()
        below("person_block", "Block").click()
        find(By.text("Block Anna?"), "the question")
        find(By.res("android", "button2"), "Cancel").click()
        assertFalse("nothing is blocked without the answer", blocked())
        below("person_block", "Block").click()
        find(By.res("android", "button1"), "Block").click()
        await("blocked") { blocked() }
        find(By.text("Blocked"), "the state")
        assertTrue(device.wait(Until.hasObject(res("person_block").text("Unblock Anna")), 10_000))
        assertFalse("nothing can be written to a blocked person", device.hasObject(res("person_write")))
        // The Network screen leaves blocked people out; the list of people shows them.
        device.pressBack()
        assertTrue(device.wait(Until.gone(By.descStartsWith("Anna, ")), 10_000))
        context.startActivity(Intent(context, ContactsActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        find(res("contacts_blocked_list"), "the blocked ones")
        find(By.desc("Anna, blocked"), "Anna among them").click()
        below("person_block", "Unblock").click()
        find(By.text("Unblock Anna?"), "the question")
        find(By.res("android", "button1"), "Unblock").click()
        await("unblocked") { !blocked() }
        assertTrue(device.wait(Until.hasObject(res("person_block").text("Block Anna")), 10_000))
        device.pressBack()
        // Back on the list, Anna is among the people again.
        assertTrue(device.wait(Until.hasObject(By.desc("Anna")), 10_000))
        assertFalse(device.hasObject(By.desc("Anna, blocked")))
    }

    @Test fun d_renameIsInTheMenu() {
        openFromNetwork()
        // The menu offers Rename once the person was read.
        below("person_block", "the page, read")
        find(res("person_more"), "the menu").click()
        find(res("contact_mailbox_drop"), "Mailbox drop-off")
        find(res("contact_report"), "Report")
        find(res("contact_rename"), "Rename").click()
        find(res("contact_name"), "the name").text = "Annie"
        find(By.res("android", "button1"), "Save").click()
        assertTrue(device.wait(Until.hasObject(res("person_title").text("Annie")), 10_000))
        assertEquals("Annie", ContactNames.read(context)[KEY])
        assertEquals("Write to Annie", find(res("person_write"), "Write").contentDescription)
    }

    @Test fun e_runningThePathIsLookedForAndTheStrictChoiceIsTheNodes() {
        openFromNetwork(running = true)
        // The node of this build answers about one person (the page asks so; PersonModelTest checks the request).
        val answer = java.util.concurrent.LinkedBlockingQueue<JSONObject>()
        NodeController.ask("network", JSONObject().put("contact", ID)) { answer.put(it) }
        val reply = answer.poll(10, TimeUnit.SECONDS) ?: error("no answer about one person")
        assertTrue(reply.toString(), reply.optBoolean("ok"))
        val people = reply.getJSONObject("result").getJSONArray("people")
        assertEquals("only the person's row", 1, people.length())
        assertEquals(ID, people.getJSONObject(0).getString("id"))
        // Nobody else is there: after the first search the person has no path, and was never reached.
        assertTrue(device.wait(Until.hasObject(By.text("No path right now")), 20_000))
        find(By.text("Not reached yet"), "when Anna was last reached")
        // Forward secrecy is on by default, so the node has a row for Anna and the strict choice is shown.
        await("the node's row") { NodeController.sessions.row(ID) != null }
        val strict = below("person_strict", "the strict choice")
        assertFalse(strict.isChecked)
        strict.click()
        await("strict") { NodeController.sessions.row(ID)?.strict == true }
        assertTrue(device.wait(Until.hasObject(res("person_strict").checked(true)), 10_000))
        below("person_strict", "the strict choice").click()
        await("not strict") { NodeController.sessions.row(ID)?.strict == false }
        assertTrue(device.wait(Until.hasObject(res("person_strict").checked(false)), 10_000))
    }

    private companion object {
        // The fixed test contact of ControlUiTest: public data only, never reached.
        const val KEY = "b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69"
        const val ID = "d21a63e356374198df8dc5f30f0b4c2087aff4bb43242f8730256d2574ed37f6"
    }
}
