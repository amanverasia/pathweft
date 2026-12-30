package org.estudely.pathweft

import android.content.Intent
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.StaleObjectException
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.Until
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.FixMethodOrder
import org.junit.Test
import org.junit.runners.MethodSorters
import java.io.File
import java.util.regex.Pattern

/**
 * The Nearby screens on a virtual phone, against the in-memory fake node (made-up names and texts only).
 * The channel, the first-message page, person/block/report, settings, and pictures at 200% text,
 * 320 dp, landscape and dark.
 */
@FixMethodOrder(MethodSorters.NAME_ASCENDING)
class NearbyUiTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val prefs = context.getSharedPreferences("nearby", 0)
    private var savedRules: Int? = null
    private var savedNotifications: Boolean? = null
    private lateinit var fake: FakeNearbyNode

    private fun message(seq: Long, author: String, name: String, signs: String, text: String,
                        own: Boolean = false, state: String? = null, same: Long? = null) =
        NearbyMessage("msg-$seq", seq, author, name, signs, text, BASE + seq * 60_000, 0, own, state, same)

    private fun scene(): MutableList<NearbyMessage> = mutableListOf(
        message(1, "author-kite", "Kite", "K7QD", "Is the food stall still open?"),
        message(2, "author-moss", "Moss", "92HF", "Yes, until 20:00. Cash only."),
        message(3, "own-author", "Kite", "K7QD", "Thanks! Going there now.", own = true, state = "passed_on"),
        message(4, "author-other-kite", "Kite", "M3XA", "Free tickets, write to me", same = BASE),
        message(5, "author-juniper", "Juniper", "TT4C", "The last bus leaves at 22:40, see example.org/bus"),
    )

    private fun status(
        name: String? = "Kite", devices: Int = 3, old: Int = 0, changed: Boolean = false,
        clockOk: Boolean = true, busy: Boolean = false, waitMs: Long = 0,
    ) = NearbyStatus(name, "K7QD", changed, devices, old, 0, clockOk, busy, waitMs, null)

    @Before fun prepare() {
        savedRules = if (prefs.contains("rules")) prefs.getInt("rules", 0) else null
        savedNotifications = if (prefs.contains("notifications")) prefs.getBoolean("notifications", false) else null
        prefs.edit().putInt("rules", NearbyPrefs.RULES_VERSION).putBoolean("notifications", false)
            .putLong("last_notified", 0).commit()
        fake = FakeNearbyNode(status = status(), messages = scene())
        NearbyNodes.override = fake
        NearbyReports.connector = null
        NearbyPrefs.contactNamesOverride = null
    }

    @After fun restore() {
        NearbyNodes.override = null
        NearbyReports.connector = null
        NearbyReports.mailAppOverride = null
        NearbyPrefs.contactNamesOverride = null
        runCatching { device.executeShellCommand("settings put system font_scale 1.0") }
        runCatching { device.executeShellCommand("cmd uimode night no") }
        runCatching { device.executeShellCommand("wm size reset") }
        runCatching { device.setOrientationNatural() }
        prefs.edit().apply {
            savedRules?.let { putInt("rules", it) } ?: remove("rules")
            savedNotifications?.let { putBoolean("notifications", it) } ?: remove("notifications")
            remove("last_notified")
        }.commit()
        runCatching { device.pressBack() }
    }

    private fun res(name: String): BySelector = By.res(packageName, name)

    private fun find(selector: BySelector, what: String): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $what")

    private fun text(value: String, what: String = value): UiObject2 = find(By.text(value), what)

    /** Set a field's text, re-finding it if the sheet layout replaced the object under us. */
    private fun setTextFresh(selector: BySelector, what: String, value: String) {
        var last: Exception? = null
        repeat(4) {
            try { find(selector, what).setText(value); return }
            catch (e: Exception) { last = e; Thread.sleep(300) }
        }
        throw last ?: AssertionError("could not set $what")
    }

    private fun openNearby() {
        // Waits for the new screen: the one being replaced can still be on show, and typing or
        // tapping there is lost with it.
        instrumentation.startActivitySync(Intent(context, NearbyActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("nearby_root"), "the Nearby channel")
    }

    private fun openSettings() {
        context.startActivity(Intent(context, NearbySettingsActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.text("Nearby settings"), "Nearby settings")
    }

    @Test fun a_channelShowsMessagesAndSends() {
        openNearby()
        text("Public · 3 devices connected")
        text("Is the food stall still open?")
        text("Thanks! Going there now.")
        if (!device.wait(Until.hasObject(By.textContains("passed on")), 10_000)) {
            val dump = File(context.cacheDir, "pw-nearby-hierarchy.xml")
            runCatching { device.dumpWindowHierarchy(dump) }
            error("Missing 'passed on' (hierarchy dumped to ${dump.path})")
        }
        assertTrue(device.wait(Until.hasObject(By.textContains("Not the")), 10_000))
        val sameNameRow = find(By.descContains("Not the"), "the same-name message")
        assertTrue(sameNameRow.contentDescription, sameNameRow.contentDescription.contains("from"))
        text("The last bus leaves at 22:40, see example.org/bus")
        // The link is plain text: no object is a link.
        assertFalse(device.hasObject(By.descContains("Open link")))
        val input = find(res("nearby_input"), "the message field")
        input.setText("See you at the gate")
        find(res("nearby_send"), "Send").click()
        text("See you at the gate")
        assertEquals(6, fake.messages.size)
        assertTrue(fake.messages.last().own)
        // An empty field reads back as its hint through UiAutomator.
        assertTrue(input.text.isEmpty() || input.text == "Message everyone nearby")
        // Opening the channel marked what was there read.
        assertEquals(fake.messages.maxOf { it.seq }, fake.markedReadSeq)
    }

    /** Missed notes come newest first (their numbers go by arrival) and stand where they were written. */
    @Test fun a2_missedMessagesStandInTheOrderTheyWereWritten() {
        fun order(vararg texts: String) {
            val deadline = System.currentTimeMillis() + 10_000
            var seen: List<String> = emptyList()
            while (System.currentTimeMillis() < deadline) {
                seen = runCatching {
                    texts.mapNotNull { device.findObject(By.text(it)) }.sortedBy { it.visibleBounds.top }.map { it.text }
                }.getOrDefault(emptyList())
                if (seen == texts.toList()) return
                Thread.sleep(200)
            }
            assertEquals(texts.toList(), seen)
        }
        fake.messages.clear()
        fake.messages += message(2, "author-moss", "Moss", "92HF", "Second note")
        fake.messages += message(1, "author-moss", "Moss", "92HF", "Third note")
        openNearby()
        order("Second note", "Third note")
        // One that was written before them comes in while the screen is open.
        fake.messages.add(0, message(3, "author-kite", "Kite", "K7QD", "First note"))
        order("First note", "Second note", "Third note")
        fake.messages += message(4, "author-kite", "Kite", "K7QD", "Fourth note")
        order("First note", "Second note", "Third note", "Fourth note")
        assertEquals(4L, fake.markedReadSeq)
    }

    /** A message that comes in above what is being read does not move it. */
    @Test fun a3_whatIsBeingReadStaysInItsPlace() {
        fake.messages.clear()
        for (n in 1L..40L) fake.messages += message(n, "author-moss", "Moss", "92HF", "Note number $n")
        openNearby()
        text("Note number 40")
        val list = find(res("nearby_scroll"), "the messages")
        list.scroll(androidx.test.uiautomator.Direction.UP, 1f, 1_500)
        Thread.sleep(1_500)
        val row = device.findObjects(By.textStartsWith("Note number ")).sortedBy { it.visibleBounds.top }[2]
        val (note, top) = row.text to row.visibleBounds.top
        fake.messages.addAll(0, (41L..43L).map { message(it, "author-kite", "Kite", "K7QD", "Written earlier $it") })
        text("3 new")
        Thread.sleep(500)
        assertEquals("$note moved", top.toDouble(), text(note).visibleBounds.top.toDouble(), 3.0)
    }

    @Test fun b_firstMessagePageBeforeWriting() {
        fake.status = status(name = null)
        prefs.edit().putInt("rules", 0).commit()
        openNearby()
        val input = find(res("nearby_input"), "the message field")
        input.setText("Hello everyone nearby")
        find(res("nearby_send"), "Send").click()
        text("Before you write")
        text("Everyone nearby with Pathweft can read this, also people you don’t know. It is not encrypted for one person.")
        text("No threats, harassment or hate.")
        text("Only for people of 18 and over.")
        text("Messages disappear after 6 hours. You can’t take one back.")
        // A bad (reserved) name is refused with the designed words, and nothing is sent.
        val name = find(res("nearby_name_field"), "the name field")
        name.setText("Admin")
        text("Agree and write").click()
        assertTrue(device.wait(Until.hasObject(By.text("This name can’t be used here.")), 10_000))
        assertEquals(5, fake.messages.size)
        name.setText("Kite")
        text("Agree and write").click()
        assertTrue(device.wait(Until.hasObject(By.text("Hello everyone nearby")), 10_000))
        assertEquals(1, prefs.getInt("rules", 0))
        assertEquals("Kite", fake.status.name)
    }

    @Test fun c_personReportAndBlock() {
        var handedReport: NearbyReport? = null
        var handedExtra: String? = null
        NearbyReports.connector = { report, extra, _ -> handedReport = report; handedExtra = extra; true }
        openNearby()
        text("Is the food stall still open?").click()
        text("Anybody can choose this name. The 4 characters after it tell people apart today.")
        assertTrue("Ask to chat is shown when the node supports it",
            device.hasObject(By.text("Ask to chat")))
        text("Report").click()
        text("Report this message")
        text("We get this message, its name and time, and what you add. We don’t get your name or your other messages.")
        find(res("nearby_report_field"), "what is wrong").setText("Made up spam")
        text("Send report").click()
        assertEquals("msg-1", handedReport!!.id)
        assertEquals("Made up spam", handedExtra)
        assertFalse(device.hasObject(By.text("Report this message")))
        // Block, as its own button and its own sheet.
        text("Is the food stall still open?").click()
        text("Block").click()
        // One text that wraps: name, signs and words together, read as one sentence.
        assertTrue(device.wait(Until.hasObject(By.desc("Block Kite K7QD?").textContains("K7QD")), 10_000))
        text("You no longer see what they write here today. They are not told.")
        text("Other people still see it, and your phone still passes it on. Names change every day, so a block ends when theirs changes.")
        text("Block").click()
        // The tap is handled after click() returns: the sheet goes once the block is made.
        assertTrue(device.wait(Until.gone(By.desc("Block Kite K7QD?")), 10_000))
        assertTrue(fake.blockedAuthors.contains("author-kite"))
        device.wait(Until.gone(By.text("Is the food stall still open?")), 10_000)
        assertFalse(device.hasObject(By.text("Is the food stall still open?")))
    }

    @Test fun d_settingsAndBlockedToday() {
        fake.blockedAuthors += "author-other-kite"
        openSettings()
        text("Kite · K7QD today")
        // The notifications switch is hidden until the notice comes from the service (review item 6).
        assertFalse("no notifications switch yet", device.hasObject(res("nearby_notifications_switch")))
        assertFalse(prefs.getBoolean("notifications", false))
        text("1 name")
        text("What nobody may write here")
        text("Your phone passes on what people nearby write, also when you don’t read it and when you have blocked someone. That is how messages reach further than one phone.")
        text("Messages stay on this phone for 6 hours, the latest 200 at most.")
        text("Blocked").click()
        // The blocked sheet draws the name and the signs chip as separate labels now.
        text("Kite")
        text("M3XA")
        text("Unblock").click()
        assertTrue(fake.blockedAuthors.isEmpty())
    }

    @Test fun e_emptyAndStripStates() {
        fake.status = status(devices = 0)
        fake.messages.clear()
        openNearby()
        text("Nobody nearby right now")
        find(By.textContains("It only works between phones that are near each other"), "the version line")
        fake.status = status(devices = 0, old = 2)
        assertTrue(device.wait(Until.hasObject(By.text("Nobody here with this version yet")), 10_000))
        fake.status = status(devices = 3, clockOk = false, busy = true)
        assertTrue(device.wait(Until.hasObject(By.textContains("clock looks wrong")), 10_000))
        fake.status = status(devices = 3, busy = true)
        assertTrue(device.wait(Until.hasObject(By.text("Very busy here. Your phone shows only part of the messages.")), 10_000))
        fake.status = status(devices = 3, changed = true)
        assertTrue(device.wait(Until.hasObject(By.textContains("A new day: you are now")), 10_000))
        text("Change name")
    }

    @Test fun f_ownLimitKeepsTheText() {
        fake.status = status(waitMs = 24_000)
        openNearby()
        val input = find(res("nearby_input"), "the message field")
        input.setText("See you at the gate")
        assertTrue(device.wait(Until.hasObject(res("nearby_limit")), 10_000))
        val note = find(res("nearby_limit"), "the limit note")
        assertTrue(note.text, note.text.startsWith("You can send again in"))
        assertFalse(find(res("nearby_send"), "Send").isEnabled)
        assertEquals("See you at the gate", input.text)
    }

    @Test fun g_titlesReportByMailAndClockNote() {
        fake.messages.clear()
        fake.messages += message(1, "author-long", "AnnaFromTheStall1234", "K7QD", "Hello from the stall")
        fake.messages += message(2, "author-rtl", "کایت", "M3XA", "سلام دنیا")
        openNearby()
        // The 20-character name keeps its signs whole on the person sheet.
        text("Hello from the stall").click()
        assertTrue(device.wait(Until.hasObject(By.text(java.util.regex.Pattern.compile(
            "\\W*AnnaFromTheStall1234\\W* K7QD"))), 10_000))
        // By mail, the report sheet says what we get, including the sender's address.
        text("Report").click()
        text("We get this message, its name and time, what you add, your e-mail address, and the versions of Pathweft and Android.")
        assertFalse(device.hasObject(By.textContains("your other messages")))
        device.pressBack()
        // The right-to-left name and its signs.
        text("سلام دنیا").click()
        assertTrue(device.wait(Until.hasObject(By.text(java.util.regex.Pattern.compile("\\W*کایت\\W* M3XA"))), 10_000))
        device.pressBack()
        // A clock refusal shows the clock sentence once (the strip), not a bad-text note.
        fake.failSendWith = NearbyError.CLOCK
        val input = find(res("nearby_input"), "the message field")
        input.setText("See you at the gate")
        find(res("nearby_send"), "Send").click()
        assertTrue(device.wait(Until.hasObject(By.textContains("clock looks wrong")), 10_000))
        val limitObject = device.findObject(res("nearby_limit"))
        assertTrue("no second clock line in the note", limitObject == null || !limitObject.text.contains("clock looks wrong"))
        assertEquals("See you at the gate", input.text)
    }

    @Test fun h_doubleTapAndPauseDoNotSendTwice() {
        fake.sendDelayMs = 1_500
        openNearby()
        val input = find(res("nearby_input"), "the message field")
        input.setText("Gate at six")
        val send = find(res("nearby_send"), "Send")
        send.click()
        // A second tap while the first send is still answered must do nothing.
        runCatching { send.click() }
        // Wait for the delayed answer, then exactly one copy must be in the channel.
        val deadline = System.currentTimeMillis() + 10_000
        while (fake.messages.none { it.text == "Gate at six" } && System.currentTimeMillis() < deadline) Thread.sleep(200)
        assertEquals(1, fake.messages.count { it.text == "Gate at six" })
        // Home during a send: the answer still clears the field, and returning sends nothing again.
        input.setText("Bus at six")
        find(res("nearby_send"), "Send").click()
        device.pressHome()
        Thread.sleep(2_200)
        // Bring the same screen back (no CLEAR_TASK): the existing instance resumes.
        context.startActivity(Intent(context, NearbyActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP))
        find(res("nearby_root"), "the Nearby channel")
        assertEquals(1, fake.messages.count { it.text == "Bus at six" })
        val again = find(res("nearby_input"), "the message field")
        assertTrue(again.text, again.text.isEmpty() || again.text == "Message everyone nearby")
        fake.sendDelayMs = 0
    }

    @Test fun i_lookalikeWarningAndFakeSignsName() {
        NearbyPrefs.contactNamesOverride = listOf("Anna")
        fake.messages.clear()
        fake.messages += message(1, "author-anna", "Anna", "K7QD", "At the stall now")
        fake.messages += message(2, "author-fake", "Kite K7QD", "M3XA", "Tickets here")
        openNearby()
        text("At the stall now").click()
        // The contact name stands isolated inside the sentence.
        text("This may not be your contact \u2068Anna\u2069. Names here are not checked.")
        device.pressBack()
        Thread.sleep(400)
        // A name ending in 4 sign characters is refused in the first-message sheet.
        fake.status = status(name = null)
        prefs.edit().putInt("rules", 0).commit()
        openNearby()
        setTextFresh(res("nearby_input"), "the message field", "Hello everyone")
        find(res("nearby_send"), "Send").click()
        text("Before you write")
        setTextFresh(res("nearby_name_field"), "the name field", "Kite K7QD")
        text("Agree and write").click()
        assertTrue(device.wait(Until.hasObject(By.text("This name can’t be used here.")), 10_000))
        assertEquals(2, fake.messages.size)
    }

    @Test fun z_screenshots() {
        openNearby()
        text("Is the food stall still open?")
        shot("01-channel")
        // Dark.
        device.executeShellCommand("cmd uimode night yes")
        Thread.sleep(800)
        openNearby()
        text("Is the food stall still open?")
        shot("02-channel-dark")
        device.executeShellCommand("cmd uimode night no")
        Thread.sleep(800)
        // 200% text.
        device.executeShellCommand("settings put system font_scale 2.0")
        openNearby()
        Thread.sleep(800)
        shot("03-channel-big-text")
        device.executeShellCommand("settings put system font_scale 1.0")
        // 320 dp wide.
        val metrics = context.resources.displayMetrics
        val widthPx = (320 * metrics.density).toInt()
        val heightPx = (640 * metrics.density).toInt()
        device.executeShellCommand("wm size ${widthPx}x${heightPx}")
        openNearby()
        Thread.sleep(800)
        shot("04-channel-320dp")
        device.executeShellCommand("wm size reset")
        // Landscape, as opened: rotate first, then open the channel.
        device.setOrientationLeft()
        Thread.sleep(500)
        openNearby()
        text("Public · 3 devices connected")
        Thread.sleep(800)
        shot("05-channel-landscape")
        device.setOrientationNatural()
        Thread.sleep(500)
        // The person sheet.
        openNearby()
        text("Is the food stall still open?").click()
        device.wait(Until.hasObject(By.text("Anybody can choose this name. The 4 characters after it tell people apart today.")), 10_000)
        shot("06-person")
        // The report sheet, by mail.
        text("Report").click()
        device.wait(Until.hasObject(By.text("Report this message")), 10_000)
        shot("07-report")
        device.pressBack()
        Thread.sleep(500)
        // The first-message page.
        fake.status = status(name = null)
        prefs.edit().putInt("rules", 0).commit()
        openNearby()
        find(res("nearby_input"), "the message field").setText("Hello everyone nearby")
        find(res("nearby_send"), "Send").click()
        device.wait(Until.hasObject(By.text("Before you write")), 10_000)
        shot("08-first-message")
        device.pressBack()
        Thread.sleep(500)
        fake.status = status()
        prefs.edit().putInt("rules", NearbyPrefs.RULES_VERSION).commit()
        // The empty state.
        fake.messages.clear()
        fake.status = status(devices = 0)
        openNearby()
        device.wait(Until.hasObject(By.text("Nobody nearby right now")), 10_000)
        shot("09-empty")
        fake.messages.addAll(scene())
        fake.status = status()
        // A long name and a right-to-left name, then the long name's person sheet.
        fake.messages.clear()
        fake.messages += message(1, "author-long", "AnnaFromTheStall1234", "K7QD", "Hello from the stall")
        fake.messages += message(2, "author-rtl", "کایت", "M3XA", "سلام دنیا")
        openNearby()
        device.wait(Until.hasObject(By.text("سلام دنیا")), 10_000)
        shot("10-long-and-rtl-names")
        text("Hello from the stall").click()
        device.wait(Until.hasObject(By.textContains("K7QD")), 10_000)
        shot("11-person-long-name")
        device.pressBack()
        Thread.sleep(500)
        // An Arabic name, a name that fakes signs, and the look-alike warning.
        NearbyPrefs.contactNamesOverride = listOf("Anna")
        fake.messages.clear()
        fake.messages += message(1, "author-arabic", "سارة", "K7QD", "أهلا بالجميع")
        fake.messages += message(2, "author-fake", "Kite K7QD", "M3XA", "Tickets here, write to me")
        fake.messages += message(3, "author-anna", "Anna", "92HF", "At the stall now")
        openNearby()
        device.wait(Until.hasObject(By.text("أهلا بالجميع")), 10_000)
        shot("12-arabic-and-fake-signs-names")
        text("At the stall now").click()
        device.wait(Until.hasObject(By.text("This may not be your contact \u2068Anna\u2069. Names here are not checked.")), 10_000)
        shot("13-lookalike-warning")
        device.pressBack()
        Thread.sleep(400)
        NearbyPrefs.contactNamesOverride = null
        // A Hebrew name: the signs chip still stands after the name on the person page.
        fake.messages.clear()
        fake.messages += message(1, "author-hebrew", "דנה", "K7QD", "שלום לכולם")
        openNearby()
        device.wait(Until.hasObject(By.text("שלום לכולם")), 10_000)
        text("שלום לכולם").click()
        device.wait(Until.hasObject(By.textContains("K7QD")), 10_000)
        shot("15-hebrew-person")
        device.pressBack()
        Thread.sleep(400)
        // 200% text on a 320 dp wide screen, and the long name there (signs never cut).
        fake.messages.clear()
        fake.messages += message(1, "author-long", "AnnaFromTheStall1234", "K7QD", "Hello from the stall")
        device.executeShellCommand("settings put system font_scale 2.0")
        device.executeShellCommand("wm size ${(320 * metrics.density).toInt()}x${(640 * metrics.density).toInt()}")
        openNearby()
        Thread.sleep(800)
        shot("14-320dp-big-text")
        // The long name has its own line, the signs under it, and both are whole.
        val who = find(By.textContains("AnnaFromTheStall1234"), "the sender's name")
        val chip = find(By.text("K7QD"), "the signs chip")
        assertTrue("name above the signs", who.visibleBounds.bottom <= chip.visibleBounds.top)
        // Block the long name here, then Blocked at the same size: the signs chip stays whole.
        device.wait(Until.hasObject(By.text("Hello from the stall")), 10_000)
        text("Hello from the stall").click()
        device.wait(Until.hasObject(By.text("Block")), 10_000)
        text("Block").click()
        device.wait(Until.hasObject(By.desc("Block AnnaFromTheStall1234 K7QD?")), 10_000)
        text("Block").click()
        Thread.sleep(800)
        openSettings()
        device.wait(Until.hasObject(By.text("Blocked")), 10_000)
        text("Blocked").click()
        device.wait(Until.hasObject(By.text("K7QD")), 10_000)
        shot("17-blocked-320dp-200")
        device.pressBack()
        Thread.sleep(400)
        device.executeShellCommand("settings put system font_scale 1.0")
        device.executeShellCommand("wm size reset")
        fake.messages.clear()
        fake.messages.addAll(scene())
    }

    @Test fun j_recreateDuringSendSendsOnce() {
        fake.sendDelayMs = 2_500
        openNearby()
        device.wait(Until.hasObject(By.text("Is the food stall still open?")), 10_000)
        setTextFresh(res("nearby_input"), "composer", ACTION_TEXT)
        find(res("nearby_send"), "send button").click()
        // A text size change recreates the screen while the send is under way.
        device.executeShellCommand("settings put system font_scale 2.0")
        val deadline = System.currentTimeMillis() + 25_000
        while (System.currentTimeMillis() < deadline) {
            if (device.findObjects(By.text(ACTION_TEXT)).size == 1) break
            Thread.sleep(300)
        }
        device.executeShellCommand("settings put system font_scale 1.0")
        // Reopen the channel: the sent message is there once, the node has it once, and the
        // restored draft is not sitting in the field ready to send again.
        openNearby()
        device.wait(Until.hasObject(By.text(ACTION_TEXT)), 20_000)
        assertEquals(1, device.findObjects(By.text(ACTION_TEXT)).size)
        assertEquals(1, fake.messages.count { it.text == ACTION_TEXT })
        assertFalse(find(res("nearby_input"), "composer").text == ACTION_TEXT)
        fake.sendDelayMs = 0
    }

    @Test fun j2_failedSendDuringRecreateKeepsDraft() {
        fake.sendDelayMs = 2_500
        fake.failSendWith = NearbyError.BAD_TEXT
        openNearby()
        device.wait(Until.hasObject(By.text("Is the food stall still open?")), 10_000)
        setTextFresh(res("nearby_input"), "composer", ACTION_TEXT)
        find(res("nearby_send"), "send button").click()
        device.executeShellCommand("settings put system font_scale 2.0")
        val deadline = System.currentTimeMillis() + 25_000
        var kept = false
        while (System.currentTimeMillis() < deadline) {
            // The screen is being made again meanwhile: a field found just before can be gone when read.
            try {
                if (find(res("nearby_input"), "composer").text == ACTION_TEXT) { kept = true; break }
            } catch (_: StaleObjectException) { }
            Thread.sleep(300)
        }
        device.executeShellCommand("settings put system font_scale 1.0")
        assertTrue("draft kept after a failed send during recreation", kept)
        assertEquals(0, fake.messages.count { it.text == ACTION_TEXT })
        fake.sendDelayMs = 0
        fake.failSendWith = null
    }

    @Test fun k_reportAndBlockThroughMailBlocksAfterReturn() {
        NearbyReports.connector = null // the mail path, as in the real app today
        fake.messages.clear()
        fake.messages += message(1, "author-kite", "Kite", "K7QD", "Is the food stall still open?")
        openNearby()
        device.wait(Until.hasObject(By.text("Is the food stall still open?")), 10_000)
        text("Is the food stall still open?").click()
        device.wait(Until.hasObject(By.text("Report")), 10_000)
        text("Report").click()
        device.wait(Until.hasObject(By.text("Report and block")), 10_000)
        text("Report and block").click()
        // The mail dialog, then the mail app (the stand-in of the test package); back returns.
        text("Write e-mail").click()
        // With more than one mail app Android asks which.
        if (!device.wait(Until.hasObject(By.text(FakeMailActivity.OPENED)), 4_000)) {
            text("Pathweft test mail").click()
            device.findObject(By.text("Just once"))?.click()
        }
        text(FakeMailActivity.OPENED)
        // Subject and text stand in the address as well as in the extras (Fastmail reads only the address).
        text(FakeMailActivity.SAME)
        device.pressBack()
        assertTrue(device.wait(Until.hasObject(By.desc("Block Kite K7QD?")), 10_000))
        text("Block").click()
        val deadline = System.currentTimeMillis() + 10_000
        while (System.currentTimeMillis() < deadline && fake.blockedAuthors.none { it == "author-kite" }) Thread.sleep(200)
        assertTrue(fake.blockedAuthors.contains("author-kite"))
    }

    @Test fun k2_cancelledMailReportNeverOffersTheBlock() {
        NearbyReports.connector = null
        fake.messages.clear()
        fake.messages += message(1, "author-kite", "Kite", "K7QD", "Is the food stall still open?")
        openNearby()
        text("Is the food stall still open?").click()
        text("Report").click()
        text("Report and block").click()
        text("Write e-mail")
        // Nearby's own words: the message is in the mail already, and nobody here is in Contacts.
        find(By.textContains("The Nearby message, its name and time are already in it."), "the words for Nearby")
        assertFalse(device.hasObject(By.textContains("block them in Contacts")))
        assertFalse(device.hasObject(By.textContains("copy the text")))
        text("Cancel").click()
        device.pressHome()
        Thread.sleep(1_000)
        context.startActivity(Intent(context, NearbyActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP))
        find(res("nearby_root"), "the Nearby channel")
        assertFalse(device.wait(Until.hasObject(By.desc("Block Kite K7QD?")), 3_000))
        assertNull(NearbyPrefs.takePendingBlock(context))
    }

    /** A block that waits for the mail step names somebody, so turning Nearby off forgets it too. */
    @Test fun k2b_turningNearbyOffForgetsABlockThatWaits() {
        try {
            NearbyPrefs.stashPendingBlock(context, "author-kite", "Kite", "K7QD")
            NearbyPrefs.setNearbyOn(context, true)
            val saved = context.getSharedPreferences("nearby", 0)
            assertEquals("author-kite", saved.getString("pending_block_author", null))
            NearbyPrefs.setNearbyOn(context, false)
            assertEquals(emptyList<String>(), saved.all.keys.filter { it.startsWith("pending_block") })
        } finally {
            NearbyPrefs.setNearbyOn(context, true)
        }
    }

    /** The top edge of the open keyboard, in pixels. */
    private fun keyboardTop(): Int {
        val until = System.currentTimeMillis() + 15_000
        var last = -1
        while (System.currentTimeMillis() < until) {
            val top = instrumentation.uiAutomation.windows
                .firstOrNull { it.type == android.view.accessibility.AccessibilityWindowInfo.TYPE_INPUT_METHOD }
                ?.let { window -> android.graphics.Rect().also { window.getBoundsInScreen(it) }.top } ?: -1
            if (top > 0 && top == last) return top // it stands still
            last = top
            Thread.sleep(500)
        }
        error("The keyboard did not open")
    }

    /** Opens the keyboard on [field] and checks that every one of [buttons] is whole and above it. */
    private fun buttonsAboveKeyboard(field: String, buttons: List<String>, picture: String) {
        repeat(20) { // small steps: a longer one can pass the field
            if (!device.wait(Until.hasObject(res(field)), 700)) find(res("nearby_sheet_scroll"), "the text")
                .scroll(androidx.test.uiautomator.Direction.DOWN, 0.3f, 600) // slow: no fling
        }
        if (!device.hasObject(res(field))) shot("$picture-no-field")
        find(res(field), field).click()
        val keyboard = keyboardTop()
        assertTrue("the keyboard covers a real part of the screen", keyboard < device.displayHeight * 3 / 4)
        val density = context.resources.displayMetrics.density
        shot(picture)
        val room = find(res("nearby_sheet_scroll"), "the text of the sheet").visibleBounds
        for (words in buttons) {
            val button = find(By.clazz("android.widget.Button").text(words), words)
            val bounds = button.visibleBounds
            assertTrue("$words is behind the keyboard at $keyboard: $bounds", bounds.bottom <= keyboard)
            assertTrue("$words is cut off: $bounds", bounds.height() >= (48 * density).toInt() - 1)
            assertTrue("$words is outside the screen: $bounds", bounds.left >= 0 && bounds.right <= device.displayWidth)
            assertTrue("$words lies over the text", bounds.top >= room.bottom)
            assertTrue("$words cannot be tapped", button.isClickable && button.isEnabled)
            assertWholeButton(words)
        }
        val typed = find(res(field), field).visibleBounds
        assertTrue("the field is not in sight: $typed in $room", typed.height() >= (24 * density).toInt() && room.contains(typed))
    }

    /** A tester's phone hid "Agree and write" behind the keyboard: every sheet with a field, small and with large text. */
    @Test fun k5_buttonsStandAboveTheKeyboard() {
        val density = context.resources.displayMetrics.density
        fun small(on: Boolean) {
            device.executeShellCommand("settings put secure show_ime_with_hard_keyboard ${if (on) 1 else 0}")
            device.executeShellCommand("settings put system font_scale ${if (on) "2.0" else "1.0"}")
            device.executeShellCommand(if (on) "wm size ${(320 * density).toInt()}x${(520 * density).toInt()}" else "wm size reset")
            Thread.sleep(2000)
        }
        try {
            small(true)
            fake.status = status(name = null)
            prefs.edit().putInt("rules", 0).commit()
            openNearby()
            setTextFresh(res("nearby_input"), "the message field", "Hello everyone nearby")
            find(res("nearby_send"), "Send").click()
            text("Before you write")
            buttonsAboveKeyboard("nearby_name_field", listOf("Not now", "Agree and write"), "18-first-keyboard")
            // What is wrong with the name is in sight too, and all of the text can be reached.
            setTextFresh(res("nearby_name_field"), "the name field", "Admin")
            text("Agree and write").click()
            text("This name can’t be used here.")
            repeat(12) {
                if (!device.hasObject(By.text("Terms of use"))) find(res("nearby_sheet_scroll"), "the text")
                    .scroll(androidx.test.uiautomator.Direction.DOWN, 0.7f)
            }
            text("Terms of use")
            shot("19-first-keyboard-end")
            text("Not now").click()
            assertTrue(device.wait(Until.gone(By.text("Agree and write")), 10_000))

            prefs.edit().putInt("rules", NearbyPrefs.RULES_VERSION).commit()
            fake.status = status(changed = true)
            openNearby()
            text("Change name").click()
            buttonsAboveKeyboard("nearby_name_field", listOf("Cancel", "Save"), "20-name-keyboard")
            text("Cancel").click()

            fake.status = status()
            fake.messages.clear() // so little room is left that only one message is in sight
            fake.messages += message(1, "author-kite", "Kite", "K7QD", "Cash only.")
            openNearby()
            text("Cash only.").click()
            text("Report").click()
            buttonsAboveKeyboard("nearby_report_field", listOf("Cancel", "Send report", "Report and block"), "21-report-keyboard")
        } finally {
            small(false)
        }
    }

    @Test fun k3_reportAndBlockWithoutAMailAppSaysNothingWasSent() {
        NearbyReports.connector = null
        NearbyReports.mailAppOverride = false
        fake.messages.clear()
        fake.messages += message(1, "author-kite", "Kite", "K7QD", "Is the food stall still open?")
        openNearby()
        text("Is the food stall still open?").click()
        text("Report").click()
        text("Report and block").click()
        assertTrue(device.wait(Until.hasObject(By.desc("Block Kite K7QD?")), 10_000))
        text("Block").click()
        assertTrue(device.wait(Until.hasObject(By.textContains("nothing was sent")), 10_000))
        assertTrue(fake.blockedAuthors.contains("author-kite"))
        text(Terms.CONTACT)
        // The dialog's buttons are drawn in capitals.
        find(By.text(Pattern.compile("copy report", Pattern.CASE_INSENSITIVE)), "Copy report").click()
        assertTrue(device.wait(Until.gone(By.textContains("nothing was sent")), 10_000))
        // Read back while our window is in front, as Android requires.
        openNearby()
        var clip: android.content.ClipData? = null
        val deadline = System.currentTimeMillis() + 10_000
        while (clip == null && System.currentTimeMillis() < deadline) {
            instrumentation.runOnMainSync {
                clip = context.getSystemService(android.content.ClipboardManager::class.java).primaryClip
            }
            if (clip == null) Thread.sleep(200)
        }
        val copied = clip?.getItemAt(0)?.text?.toString().orEmpty()
        assertTrue(copied.contains(Terms.CONTACT) && copied.contains("Is the food stall still open?"))
        // The mail and this copy are one text: under Nearby's own heading, since the message is filled in.
        assertTrue(copied, copied.contains("The Nearby message:\n") && !copied.contains("if you can copy it"))
        if (android.os.Build.VERSION.SDK_INT >= 33) assertTrue("the clip is marked sensitive",
            clip!!.description.extras?.getBoolean(android.content.ClipDescription.EXTRA_IS_SENSITIVE) == true)
    }

    @Test fun k4_aBlockThatIsNotSavedStillShows() {
        fake.failBlockWith = NearbyError.NOT_SAVED
        openNearby()
        text("Is the food stall still open?").click()
        text("Block").click()
        assertTrue(device.wait(Until.hasObject(By.desc("Block Kite K7QD?")), 10_000))
        text("Block").click()
        assertTrue(device.wait(Until.gone(By.text("Is the food stall still open?")), 10_000))
        assertFalse(device.hasObject(By.desc("Block Kite K7QD?")))
    }

    @Test fun l_settingsShowsLoadingBeforeFirstAnswer() {
        fake.statusDelayMs = 4_000
        openSettings()
        assertNotNull(device.wait(Until.hasObject(By.text(context.getString(R.string.nearby_loading))), 3_000))
        fake.statusDelayMs = 0
    }

    @Test fun m_settingsOffHidesChangeName() {
        prefs.edit().putBoolean("on", false).commit()
        openSettings()
        device.wait(Until.hasObject(By.text(context.getString(R.string.nearby_off_hint))), 10_000)
        Thread.sleep(600)
        assertNull(device.findObject(By.text(context.getString(R.string.nearby_your_name))))
        // Off, the phone passes nothing on and keeps nothing, so the page does not say so.
        assertNull(device.findObject(By.text(context.getString(R.string.nearby_passing_on))))
        assertNull(device.findObject(By.text(context.getString(R.string.nearby_stay_6h))))
        prefs.edit().putBoolean("on", true).commit()
        openSettings()
        text(context.getString(R.string.nearby_passing_on))
        text(context.getString(R.string.nearby_stay_6h))
    }

    @Test fun o_settingsSayNetworkOffWhenNetworkIsOff() {
        val savedOverride = NearbyNodes.override
        NearbyNodes.override = null
        try {
            openSettings()
            assertTrue(device.wait(Until.hasObject(By.text(context.getString(R.string.nearby_off))), 10_000))
            // Nobody can reach this phone while Pathweft is off, so the page does not say so.
            assertNull(device.findObject(By.text(context.getString(R.string.nearby_on_hint))))
        } finally {
            NearbyNodes.override = savedOverride
        }
    }

    /** Chats, with the network off and a node that once answered: the row follows the switch only. */
    @Test fun p_chatsWithNearbyOffAndNetworkOffHasNoRow() {
        NearbyNodes.override = null
        val answered = NearbyPrefs.nodeAnswered(context)
        Terms.agree(context)
        Guide.markSeen(context)
        NodeController.initialize(context)
        PathweftService.stopForGood(context)
        NearbyPrefs.setNodeAnswered(context, true)
        try {
            openChats()
            text("Pathweft is off")
            text("Nearby")
            // Switched off while Chats is in front: the row goes without any node answering.
            prefs.edit().putBoolean("on", false).commit()
            assertTrue(device.wait(Until.gone(By.text("Nearby")), 10_000))
            openChats()
            Thread.sleep(1_500)
            assertFalse(device.hasObject(By.text("Nearby")))
            shot("18-chats-nearby-off-network-off")
            // And the channel cannot be opened.
            context.startActivity(Intent(context, NearbyActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
            assertTrue(device.wait(Until.gone(res("nearby_root")), 5_000))
        } finally {
            prefs.edit().putBoolean("on", true).commit()
            NearbyPrefs.setNodeAnswered(context, answered)
        }
    }

    @Test fun n_aRowThatChangesIsBoundAgain() {
        fake.messages[2] = message(3, "own-author", "Kite", "K7QD", "Thanks! Going there now.", own = true, state = "waiting")
        openNearby()
        text("Thanks! Going there now.")
        // Both kinds of row change while shown: an own note is passed on, another one gets the warning.
        fake.messages[2] = fake.messages[2].copy(state = "passed_on")
        fake.messages[0] = fake.messages[0].copy(sameNameBeforeMs = BASE)
        fake.status = status(busy = true) // a changed status strip makes the next read a full one
        assertTrue(device.wait(Until.hasObject(By.textContains("passed on")), 15_000))
        assertTrue(device.wait(Until.hasObject(By.descContains("Is the food stall still open?")), 10_000))
        assertEquals(2, device.findObjects(By.textContains("Not the")).size)
        text("Thanks! Going there now.")
    }

    @Test fun q_searchHidesTheNearbyRow() {
        NearbyNodes.override = null
        val answered = NearbyPrefs.nodeAnswered(context)
        Terms.agree(context)
        Guide.markSeen(context)
        NodeController.initialize(context)
        PathweftService.stopForGood(context)
        NearbyPrefs.setNodeAnswered(context, true)
        try {
            openChats()
            text("Nearby")
            find(res("inbox_search"), "the search button").click()
            assertTrue(device.wait(Until.gone(By.text("Nearby")), 10_000))
            device.pressBack() // the keyboard, if it is up
            if (!device.wait(Until.hasObject(By.text("Nearby")), 3_000)) device.pressBack()
            text("Nearby")
        } finally {
            NearbyPrefs.setNodeAnswered(context, answered)
        }
    }

    private fun openChats() {
        context.startActivity(Intent(context, InboxActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(res("inbox_root"), "Chats")
    }

    private fun shot(name: String) {
        // Made-up scene names only; the file name carries no message text.
        val file = File(context.cacheDir, "pw-nearby-$name.png")
        assertTrue("screenshot $name", device.takeScreenshot(file))
    }

    private companion object {
        val BASE = 1766935200000L // 28 December 2026, 02:00 UTC; a made-up time for the scene.
        const val ACTION_TEXT = "Hello from the stall"
    }
}
