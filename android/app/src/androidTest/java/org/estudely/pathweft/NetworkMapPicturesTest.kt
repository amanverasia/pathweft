package org.estudely.pathweft

import android.content.Intent
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.view.accessibility.AccessibilityEvent
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assume.assumeTrue
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.time.ZoneId
import java.time.ZonedDateTime
import java.util.Locale
import java.util.concurrent.atomic.AtomicInteger

/**
 * The map screen built from made-up data (Bea, Dev, Eli, Sam, Mira, Chen, Lea as in the design pictures):
 * tap a person, read the card, switch between picture and list, and survive rotation. With
 * `-e pictures true` it also saves pictures (dark, light, text at 200%, internet only, empty, 40 people)
 * to `Android/data/<package>/files/pictures/`, like [PersonPicturesTest]. Nothing is sent.
 */
class NetworkMapPicturesTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val folder = File(context.getExternalFilesDir(null), "pictures")

    private val animatorScale = shell("settings get global animator_duration_scale")

    @After fun putBack() {
        NetworkMapActivity.pictureScreen = null
        NetworkMapActivity.pictureMoves = null
        NetworkMapActivity.pictureDot = null
        try {
            shell(if (animatorScale == "null") "settings delete global animator_duration_scale"
                else "settings put global animator_duration_scale $animatorScale")
            shell("settings put system font_scale 1.0")
            shell("wm size reset")
            shell("cmd uimode night no")
            device.setOrientationNatural()
        } catch (_: Exception) {
        }
    }

    private fun shell(command: String): String =
        ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand(command))
            .use { String(it.readBytes()).trim() }

    private fun today(hour: Int, minute: Int) =
        ZonedDateTime.now().withHour(hour).withMinute(minute).withSecond(0).withNano(0).toInstant().toEpochMilli()

    private fun internet(active: List<String>, state: String = "on", enabled: Boolean = true, relays: Int = 3) =
        InternetModel(JSONObject()
            .put("enabled", enabled).put("state", state)
            .put("contacts", JSONArray().also { rows -> active.forEach { id ->
                rows.put(JSONObject().put("contact", id).put("state", "active").put("public_key", "key-$id")) } })
            .put("relays", JSONArray().also { rows -> repeat(relays) { rows.put(JSONObject().put("in_use", true)) } }))

    private fun build(people: List<NetworkReply.Person>, links: List<NetworkReply.Link>,
        contacts: List<Contact>, model: InternetModel): NetworkMapScreen =
        NetworkMapModel.build(NetworkInput(running = true,
            reply = NetworkReply(today(18, 12), today(18, 21), true, true, null, people, emptyList(), links),
            contacts = contacts, nowMs = today(18, 21), internet = model, lan = LanInput(on = true),
            bluetooth = BluetoothInput(listening = true),
            times = NetworkTimes(ZoneId.systemDefault(), Locale.ENGLISH, true)),
            MapResourceTexts(context.resources), ResourceTexts(context.resources))

    private fun person(id: String, low: Int = 1, high: Int = low, key: Long? = 1, over: String = "lan",
        transport: String? = null, waiting: Int = 0, since: Long? = null, reached: Long? = null) =
        NetworkReply.Person(id, NetworkReply.Path(over, low, high, transport, key, since), false, reached, waiting)

    private fun away(id: String, waiting: Int = 0, reached: Long? = null) =
        NetworkReply.Person(id, null, false, reached, waiting)

    private fun link(key: Long, over: String = "lan", contact: String? = null, transport: String? = null) =
        NetworkReply.Link(key, over, transport, neighbour = true, contact = contact)

    private val ids = listOf("bea", "dev", "eli", "sam", "mira", "chen", "lea")
    private val names = mapOf("bea" to "Bea", "dev" to "Dev", "eli" to "Eli", "sam" to "Sam",
        "mira" to "Mira", "chen" to "Chen", "lea" to "Lea", "fay" to "Fay", "tom" to "Tom",
        "nia" to "Nia", "ola" to "Ola", "paz" to "Paz") +
        (1..5).associate { "kid$it" to "Kid$it" }

    private fun mixed() = build(
        people = listOf(
            person("bea", over = "bluetooth", key = 10),
            person("dev", key = 11),
            person("eli", over = "direct_wifi", transport = "wifi_direct", key = 12),
            person("sam", 2, key = 11, since = today(18, 2), reached = today(18, 19)),
            away("mira"),
            away("chen", waiting = 1),
            away("lea", reached = today(18, 21) - 20 * 3_600_000L - 41 * 60_000L),
        ),
        links = listOf(link(10, "bluetooth", "bea"), link(11, contact = "dev"),
            link(12, "direct_wifi", "eli", "wifi_direct")),
        contacts = ids.map { Contact(it, names.getValue(it)) },
        model = internet(listOf("dev", "mira", "chen")),
    )

    /** The testers' normal case: 6 near (4 direct over mixed ways, 2 behind Fay) and 5 by internet. */
    private fun sixPeople() = build(
        people = listOf(
            person("bea", over = "bluetooth", key = 10),
            person("dev", key = 11),
            person("eli", over = "direct_wifi", transport = "wifi_direct", key = 12),
            person("fay", over = "bluetooth", key = 13),
            person("sam", 2, key = 13),
            person("tom", 2, key = 13),
            away("mira"),
            away("chen", waiting = 1),
            away("nia"),
            away("ola"),
            away("paz"),
            away("lea", reached = today(18, 21) - 20 * 3_600_000L - 41 * 60_000L),
        ),
        links = listOf(link(10, "bluetooth", "bea"), link(11, contact = "dev"),
            link(12, "direct_wifi", "eli", "wifi_direct"), link(13, "bluetooth", "fay")),
        contacts = listOf("bea", "dev", "eli", "fay", "sam", "tom", "mira", "chen", "nia", "ola", "paz", "lea")
            .map { Contact(it, names.getValue(it)) },
        model = internet(listOf("mira", "chen", "nia", "ola", "paz")),
    )

    private fun internetOnly() = build(
        people = listOf(away("bea"), away("dev"), away("mira")),
        links = emptyList(),
        contacts = listOf("bea", "dev", "mira").map { Contact(it, names.getValue(it)) },
        model = internet(listOf("bea", "dev", "mira")),
    )

    private fun empty() = build(emptyList(), emptyList(), emptyList(),
        internet(emptyList(), state = "off", enabled = false, relays = 0))

    private fun forty(waiting: Int = 0): NetworkMapScreen {
        val nearIds = (1..20).map { "near%02d".format(it) }
        val netIds = (1..20).map { "net%02d".format(it) }
        val contacts = nearIds.map { Contact(it, "Person" + it.removePrefix("near")) } +
            netIds.map { Contact(it, "Online" + it.removePrefix("net")) }
        return build(
            nearIds.mapIndexed { index, id -> person(id, key = 100L + index) } + netIds.map { away(it, waiting = waiting) },
            nearIds.mapIndexed { index, id -> link(100L + index, contact = id) },
            contacts,
            internet(netIds, relays = 3),
        )
    }

    /** Five people behind Dev: next to each other below him, the last of them as +N. */
    private fun behindFive() = build(
        people = listOf(person("dev", key = 200)) +
            (1..5).map { person("kid$it", 2, key = 200) } +
            listOf(away("mira"), away("chen", waiting = 1)),
        links = listOf(link(200, contact = "dev")),
        contacts = (listOf("dev") + (1..5).map { "kid$it" } + listOf("mira", "chen"))
            .map { Contact(it, names.getValue(it)) },
        model = internet(listOf("mira", "chen")),
    )

    private fun open(screen: NetworkMapScreen) {
        NetworkMapActivity.pictureScreen = screen
        context.startActivity(Intent(context, NetworkMapActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        val shown = device.wait(Until.hasObject(By.res(packageName, "network_map_view")), 10_000) ||
            device.wait(Until.hasObject(By.res(packageName, "network_map_list")), 5_000)
        check(shown) { "the map did not open" }
        device.waitForIdle()
    }

    private fun shot(name: String) {
        device.waitForIdle()
        SystemClock.sleep(700)
        check(device.takeScreenshot(File(folder, "$name.png"))) { "no picture $name" }
    }

    @Test fun tapCardListPictureAndRotation() {
        shell("settings put system font_scale 1.0")
        shell("cmd uimode night no")
        open(mixed())
        val sam = device.wait(Until.hasObject(By.descStartsWith("Sam.")), 10_000)
        assertTrue(sam)
        device.findObject(By.descStartsWith("Sam.")).click()
        assertTrue(device.wait(Until.hasObject(By.textContains("through Dev")), 10_000))
        assertTrue(device.hasObject(By.text("Write")))
        assertTrue(device.hasObject(By.text("Open page")))
        // The person stands above the card with name and caption: 38 dp below the 24 dp of the touch area.
        SystemClock.sleep(700)
        val person = device.findObject(By.descStartsWith("Sam.")).visibleBounds
        val card = device.findObject(By.res(packageName, "network_map_card")).visibleBounds
        assertTrue("$person above $card", person.bottom + 38 * context.resources.displayMetrics.density <= card.top)
        // Rotation keeps the card (the screen is rebuilt over the same made-up data).
        device.setOrientationLeft()
        assertTrue(device.wait(Until.hasObject(By.textContains("through Dev")), 10_000))
        device.setOrientationNatural()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_map_view")), 10_000))
        device.findObject(By.text("Close")).click()
        device.waitForIdle()
        SystemClock.sleep(400)
        assertFalse(device.hasObject(By.res(packageName, "network_map_card")))
        // The list has the same people and ways, in the same order.
        device.findObject(By.res(packageName, "network_map_mode")).click()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_map_list")), 10_000))
        assertTrue(device.hasObject(By.text("Bea")))
        assertTrue(device.hasObject(By.textContains("3 relays in use")))
        assertTrue(device.hasObject(By.text("Lea")))
        assertTrue(device.hasObject(By.textContains("Last reached yesterday")))
        device.findObject(By.descStartsWith("Mira.")).click()
        assertTrue(device.wait(Until.hasObject(By.textContains("until Mira")), 10_000))
        assertTrue(device.hasObject(By.text("Write")))
        device.findObject(By.res(packageName, "network_map_mode")).click()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_map_view")), 10_000))
    }

    /** Opened on a low screen the list comes first; a picture that is already open stays when the phone is turned. */
    @Test fun lowScreenStartsWithTheList() {
        shell("settings put system font_scale 1.0")
        val view = By.res(packageName, "network_map_view")
        val list = By.res(packageName, "network_map_list")
        open(mixed())
        assertTrue(device.hasObject(view))
        device.setOrientationLeft()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_map_screen")), 10_000))
        SystemClock.sleep(3_000)
        assertTrue(device.hasObject(view))
        assertFalse(device.hasObject(list))
        open(mixed())
        assertTrue(device.wait(Until.hasObject(list), 10_000))
        assertFalse(device.hasObject(view))
        device.setOrientationNatural()
    }

    /** The card of a +N stays open when a new answer comes and when the phone is turned. */
    @Test fun groupCardStaysOpen() {
        shell("settings put system font_scale 1.0")
        open(forty())
        assertTrue(device.wait(Until.hasObject(By.descContains("Online20")), 10_000))
        device.findObject(By.descContains("Online20")).click()
        assertTrue(device.wait(Until.hasObject(By.text("Online06")), 10_000))
        // The next look of the screen, at most two seconds later, finds other numbers.
        NetworkMapActivity.pictureScreen = forty(waiting = 3)
        SystemClock.sleep(5_000)
        assertTrue(device.hasObject(By.res(packageName, "network_map_card")))
        assertTrue(device.hasObject(By.text("Online06")))
        device.setOrientationLeft()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_map_card")), 10_000))
        device.setOrientationNatural()
        assertTrue(device.wait(Until.hasObject(By.text("Online06")), 10_000))
        device.findObject(By.text("Close")).click()
        SystemClock.sleep(3_000)
        assertFalse(device.hasObject(By.res(packageName, "network_map_card")))
    }

    /** Whether a dot runs, and how high the picture is. */
    private fun map(): Pair<Boolean, Int> {
        var found = false to 0
        instrumentation.runOnMainSync {
            ActivityLifecycleMonitorRegistry.getInstance().getActivitiesInStage(Stage.RESUMED).firstOrNull()
                ?.findViewById<NetworkMapView>(R.id.network_map_view)?.let { found = it.moving to it.height }
        }
        return found
    }

    /** How often a dot was seen within the next [ms], and the time from the first to the last sight of it. */
    private fun dotTime(ms: Long): Pair<Int, Long> {
        val end = SystemClock.uptimeMillis() + ms
        var seen = 0
        var first = 0L
        var last = 0L
        while (SystemClock.uptimeMillis() < end) {
            if (map().first) {
                last = SystemClock.uptimeMillis()
                if (seen++ == 0) first = last
            }
            SystemClock.sleep(15)
        }
        return seen to last - first
    }

    /** Leaving the page ends a dot. What happens meanwhile is there to read on return, without a dot and not said. */
    @Test fun leavingThePageEndsTheDot() {
        shell("settings put system font_scale 1.0")
        shell("settings put global animator_duration_scale 1")
        val said = AtomicInteger()
        instrumentation.uiAutomation.setOnAccessibilityEventListener { event ->
            if (event.eventType == AccessibilityEvent.TYPE_ANNOUNCEMENT && event.packageName == packageName) said.incrementAndGet()
        }
        fun back() {
            context.startActivity(Intent(context, NetworkMapActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_map_latest")), 10_000))
        }
        NetworkMapActivity.pictureMoves = emptyList()
        open(mixed())
        assertTrue(device.wait(Until.hasObject(By.descStartsWith("Mira.")), 10_000))
        val out = NetworkMove(System.currentTimeMillis(), "mira", MoveDir.OUT, MoveOver.INTERNET)
        NetworkMapActivity.pictureMoves = listOf(out)
        val end = SystemClock.uptimeMillis() + 5_000
        while (!map().first && SystemClock.uptimeMillis() < end) SystemClock.sleep(15)
        // Leaves while the dot runs, and looks at the page itself: it is not in front any more.
        var left = true
        instrumentation.runOnMainSync {
            val page = ActivityLifecycleMonitorRegistry.getInstance().getActivitiesInStage(Stage.RESUMED).first()
            val view = page.findViewById<NetworkMapView>(R.id.network_map_view)
            assertTrue("the dot runs", view.moving)
            page.moveTaskToBack(true)
            view.postDelayed({ left = view.moving }, 1_000)
        }
        SystemClock.sleep(1_500)
        assertFalse("the dot ended", left)
        back()
        assertEquals("no dot on return", 0, dotTime(3_000).first)
        assertEquals("said once", 1, said.get())
        device.pressHome()
        SystemClock.sleep(1_000)
        NetworkMapActivity.pictureMoves = listOf(NetworkMove(System.currentTimeMillis(), "mira", MoveDir.IN, MoveOver.INTERNET), out)
        SystemClock.sleep(5_500)
        back()
        assertEquals("no late dot", 0, dotTime(3_000).first)
        assertTrue(device.findObject(By.res(packageName, "network_map_latest")).text.endsWith("Mira’s phone confirmed a message"))
        assertEquals("not said late", 1, said.get())
        instrumentation.uiAutomation.setOnAccessibilityEventListener(null)
    }

    /** A dot runs once and the words stay: after the next looks of the screen, in the list, and when the phone is turned. */
    @Test fun dotRunsOnceAndTheWordsStay() {
        shell("settings put system font_scale 1.0")
        shell("settings put global animator_duration_scale 1")
        val said = AtomicInteger()
        instrumentation.uiAutomation.setOnAccessibilityEventListener { event ->
            if (event.eventType == AccessibilityEvent.TYPE_ANNOUNCEMENT && event.packageName == packageName) said.incrementAndGet()
        }
        val line = By.res(packageName, "network_map_latest")
        NetworkMapActivity.pictureMoves = emptyList()
        open(mixed())
        assertTrue(device.wait(Until.hasObject(By.descStartsWith("Mira.")), 10_000))
        assertFalse(device.hasObject(line))
        val height = map().second
        val phone = device.findObject(By.descStartsWith("Mira.")).visibleBounds
        val out = NetworkMove(System.currentTimeMillis(), "mira", MoveDir.OUT, MoveOver.INTERNET)
        NetworkMapActivity.pictureMoves = listOf(out)
        val (seen, ran) = dotTime(4_500)
        assertTrue("the dot ran for $ran ms, seen $seen times", seen > 5 && ran in 500L..1_200L)
        assertTrue(device.findObject(line).text.endsWith("Message to Mira left, by internet"))
        assertEquals("the picture kept its height", height, map().second)
        assertEquals("and its place", phone, device.findObject(By.descStartsWith("Mira.")).visibleBounds)
        assertEquals("said once", 1, said.get())
        assertEquals("no dot again", 0, dotTime(4_500).first)
        assertEquals("not said again", 1, said.get())
        // In the list: other words, no dot, and none later in the picture.
        device.findObject(By.res(packageName, "network_map_mode")).click()
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_map_list")), 10_000))
        assertTrue(device.findObject(line).text.endsWith("Message to Mira left, by internet"))
        val back = NetworkMove(System.currentTimeMillis(), "mira", MoveDir.IN, MoveOver.INTERNET, test = true)
        NetworkMapActivity.pictureMoves = listOf(back, out)
        assertEquals("no dot in the list", 0, dotTime(3_000).first)
        assertTrue(device.findObject(line).text.endsWith("Mira’s phone confirmed a test message"))
        assertEquals("said once more", 2, said.get())
        device.findObject(By.res(packageName, "network_map_mode")).click()
        assertEquals("no late dot", 0, dotTime(3_000).first)
        device.setOrientationLeft()
        assertTrue(device.wait(Until.hasObject(line), 10_000))
        assertEquals("no dot after turning", 0, dotTime(3_000).first)
        assertEquals("not said after turning", 2, said.get())
        device.setOrientationNatural()
        instrumentation.uiAutomation.setOnAccessibilityEventListener(null)
        // Animations off: only the words.
        shell("settings put global animator_duration_scale 0")
        NetworkMapActivity.pictureMoves = listOf(NetworkMove(System.currentTimeMillis(), "bea", MoveDir.OUT, MoveOver.BLUETOOTH))
        assertEquals("no dot with animations off", 0, dotTime(3_000).first)
        assertTrue(device.findObject(line).text.endsWith("Message to Bea left, by Bluetooth"))
    }

    /** Pictures of a dot half way, and of the words in the list. */
    @Test fun dotPictures() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("pictures") == "true")
        folder.mkdirs()
        val line = By.res(packageName, "network_map_latest")
        fun open(name: String, move: NetworkMove, font: String = "1.0", list: Boolean = false) {
            shell("settings put system font_scale $font")
            NetworkMapActivity.pictureMoves = listOf(move)
            NetworkMapActivity.pictureDot = 0.5f
            open(mixed())
            // The screen of the picture before may still be closing.
            SystemClock.sleep(1_500)
            val listed = By.res(packageName, "network_map_list")
            if (device.hasObject(listed) != list) device.findObject(By.res(packageName, "network_map_mode")).click()
            check(device.wait(if (list) Until.hasObject(listed) else Until.gone(listed), 10_000)) { "wrong view" }
            check(device.wait(Until.hasObject(line), 10_000)) { "no line" }
            if (list) {
                // The end of the list, to see that the line covers nobody.
                device.findObject(listed).scroll(androidx.test.uiautomator.Direction.DOWN, 5f)
            }
            shot(name)
        }
        val out = NetworkMove(today(18, 21), "mira", MoveDir.OUT, MoveOver.INTERNET)
        shell("cmd uimode night yes")
        open("map-dot-out", out)
        open("map-dot-in", NetworkMove(today(18, 21), "bea", MoveDir.IN, MoveOver.BLUETOOTH))
        open("map-list-now", out, list = true)
        open("map-dot-font20", NetworkMove(today(18, 21), "eli", MoveDir.OUT, MoveOver.DIRECT_WIFI, test = true), font = "2.0")
        open("map-list-now-font20", out, font = "2.0", list = true)
        shell("cmd uimode night no")
        open("map-dot-light", out)
        shell("settings put system font_scale 1.0")
    }

    @Test fun pictures() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("pictures") == "true")
        folder.mkdirs()
        shell("cmd uimode night yes")
        open(mixed())
        shot("map-dark")
        shell("cmd uimode night no")
        open(mixed())
        shot("map-light")
        shell("settings put system font_scale 2.0")
        open(mixed())
        check(device.wait(Until.hasObject(By.res(packageName, "network_map_list")), 10_000)) { "list did not open first" }
        shot("map-font20")
        shell("settings put system font_scale 1.0")
        shell("cmd uimode night yes")
        open(sixPeople())
        shot("map-six")
        open(behindFive())
        shot("map-behind5")
        open(mixed())
        check(device.wait(Until.hasObject(By.textContains("Near you 4")), 10_000)) { "mixed screen did not open" }
        device.findObject(By.descStartsWith("Sam.")).click()
        check(device.wait(Until.hasObject(By.textContains("through Dev")), 10_000)) { "card did not open" }
        shot("map-card")
        device.findObject(By.text("Close")).click()
        device.waitForIdle()
        SystemClock.sleep(400)
        device.findObject(By.res(packageName, "network_map_tray_toggle")).click()
        check(device.wait(Until.hasObject(By.textContains("Last reached yesterday")), 10_000)) { "tray did not open" }
        shot("map-tray")
        device.findObject(By.res(packageName, "network_map_mode")).click()
        check(device.wait(Until.hasObject(By.res(packageName, "network_map_list")), 10_000)) { "list did not open" }
        shot("map-list")
        open(internetOnly())
        shot("map-internet-only")
        device.findObject(By.descStartsWith("Mira.")).click()
        check(device.wait(Until.hasObject(By.textContains("until Mira")), 10_000)) { "card did not open" }
        shot("map-card-internet")
        shell("settings put system font_scale 2.0")
        open(mixed())
        if (device.hasObject(By.res(packageName, "network_map_list")))
            device.findObject(By.res(packageName, "network_map_mode")).click()
        check(device.wait(Until.hasObject(By.res(packageName, "network_map_view")), 10_000)) { "no picture" }
        shot("map-picture20")
        shell("settings put system font_scale 1.0")
        open(empty())
        shot("map-empty")
        open(forty())
        shot("map-40")
        open(sixPeople())
        device.setOrientationLeft()
        device.waitForIdle()
        SystemClock.sleep(700)
        shot("map-landscape")
        device.setOrientationNatural()
        device.waitForIdle()
        SystemClock.sleep(400)
        shell("cmd uimode night no")
    }
}
