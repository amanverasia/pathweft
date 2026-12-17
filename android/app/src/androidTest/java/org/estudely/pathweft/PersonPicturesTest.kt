package org.estudely.pathweft

import android.content.Intent
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiScrollable
import androidx.test.uiautomator.UiSelector
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.time.ZoneId
import java.time.ZonedDateTime
import java.util.Locale
import java.util.concurrent.TimeUnit

/**
 * Pictures of the page of one person in every state, and of the list of people, to compare with the approved design
 * (`mine/person-light.png` and `-dark.png`): day and night, text at 1.3 and 2.0 and a screen 320 dp wide. The page is
 * told what to show through [PersonActivity.pictureInput]; nothing is sent. Runs only with `-e pictures true`. The
 * pictures go to `Android/data/<package>/files/pictures/`. Text size, width and night are put back afterwards.
 */
class PersonPicturesTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val folder = File(context.getExternalFilesDir(null), "pictures")
    private val settings = context.getSharedPreferences("node", 0)
    private val names = context.getSharedPreferences("contacts", 0)
    private var savedSettings: String? = null
    private var savedNames: String? = null
    /** JUnit runs [putBack] also when the pictures were not asked for; then there is nothing to put back. */
    private var asked = false

    @Before fun onlyWhenAsked() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("pictures") == "true")
        asked = true
        folder.mkdirs()
        savedSettings = settings.getString("settings", null)
        savedNames = names.getString("names", null)
        Terms.agree(context)
        NodeController.initialize(context)
    }

    @After fun putBack() {
        if (!asked) return
        PersonActivity.pictureInput = null
        shell("settings put system font_scale 1.0")
        shell("wm size reset")
        shell("cmd uimode night no")
        listOf(RAVI_ID, STRANGER).forEach { NodeController.submit("contact_unblock", JSONObject().put("contact", it)).get(10, TimeUnit.SECONDS) }
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
        names.edit().apply { savedNames?.let { putString("names", it) } ?: remove("names") }.commit()
    }

    private fun shell(command: String) {
        ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand(command)).use { it.readBytes() }
    }

    private fun shot(name: String) {
        device.waitForIdle()
        SystemClock.sleep(700)
        check(device.takeScreenshot(File(folder, "$name.png"))) { "no picture $name" }
    }

    private fun today(hour: Int, minute: Int) =
        ZonedDateTime.now().withHour(hour).withMinute(minute).withSecond(0).withNano(0).toInstant().toEpochMilli()

    private val anna = PersonInput.Known("ab".repeat(64), "Anna", blocked = false)

    /** The state of the picture in the design: a path over Bluetooth through another device, keys that change. */
    private fun path(read: PersonInput) = read.copy(
        known = anna, running = true, starting = false,
        reply = PersonReply(today(12, 32), true, PersonReply.Row(PersonReply.Path("bluetooth", 2, 2, today(12, 29)), false, today(12, 31), 0)),
        code = PersonSafetyCode.Shown("66537 40946 69018 36066 19702 37685"), keysChange = true,
        sessions = SessionsView(true, listOf(SessionRow(ANNA_ID, "secure", "established", false, null, null, false, emptyList()))),
        apps = listOf("Weather Notes"), nowMs = today(12, 32),
        times = NetworkTimes(ZoneId.systemDefault(), Locale.ENGLISH, true),
    )

    private fun open(input: (PersonInput) -> PersonInput) {
        PersonActivity.pictureInput = input
        context.startActivity(Intent(context, PersonActivity::class.java).putExtra(PersonActivity.EXTRA_CONTACT, ANNA_ID)
            .putExtra(PersonActivity.EXTRA_NAME, "Anna").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        check(device.wait(Until.hasObject(By.res(packageName, "person_code")), 10_000)) { "the page did not open" }
    }

    private fun bottom() {
        if (device.hasObject(By.scrollable(true))) UiScrollable(UiSelector().scrollable(true)).scrollToEnd(10)
    }

    private fun every(name: String, picture: () -> Unit) {
        for ((suffix, setup) in listOf<Pair<String, () -> Unit>>(
            "light" to {},
            "dark" to { shell("cmd uimode night yes") },
            "font13" to { shell("settings put system font_scale 1.3") },
            "font20" to { shell("settings put system font_scale 2.0") },
            "320dp" to { shell("wm size 840x1680") },
        )) {
            setup()
            picture()
            shot("$name-$suffix")
            bottom()
            shot("$name-$suffix-end")
            shell("settings put system font_scale 1.0")
            shell("wm size reset")
            shell("cmd uimode night no")
        }
    }

    @Test fun pictures() {
        every("person-path") { open(::path) }
        // A path of one link or more: other devices may be in between, without a ring.
        every("person-maybe") {
            open { path(it).copy(reply = PersonReply(today(12, 32), true,
                PersonReply.Row(PersonReply.Path("bluetooth", 1, 3, today(12, 29)), false, today(12, 31), 0))) }
        }
        every("person-away") {
            open { path(it).copy(reply = PersonReply(today(12, 32), true,
                PersonReply.Row(null, true, today(12, 32) - 26 * 3_600_000L, 1))) }
        }
        every("person-restart") {
            open { path(it).copy(sessions = SessionsView(true, listOf(SessionRow(ANNA_ID, "secure", "established", true,
                RestartRequest("fallback", today(11, 58), false), null, true,
                listOf(RestartMark(ANNA_ID, 1, today(9, 12) - 6 * 86_400_000L, "confirmed", "hello")))))) }
        }
        every("person-blocked") { open { path(it).copy(known = anna.copy(blocked = true), reply = null) } }
        // The menu at the top.
        open(::path)
        device.findObject(By.res(packageName, "person_more")).click()
        device.wait(Until.hasObject(By.res(packageName, "contact_report")), 5000)
        shot("person-menu-light")
        device.pressBack()
        shell("cmd uimode night yes")
        open(::path)
        device.findObject(By.res(packageName, "person_more")).click()
        device.wait(Until.hasObject(By.res(packageName, "contact_report")), 5000)
        shot("person-menu-dark")
        device.pressBack()
        shell("cmd uimode night no")
        people()
    }

    /** The list of people with somebody blocked who is a contact and somebody who is not. */
    private fun people() {
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().put(KEY).put(RAVI_KEY)).put("routes", JSONArray())
        settings.edit().putString("settings", json.toString()).commit()
        names.edit().putString("names", JSONObject().put(KEY, "Anna").put(RAVI_KEY, "Ravi").toString()).commit()
        for (id in listOf(RAVI_ID, STRANGER)) NodeController.submit("contact_block", JSONObject().put("contact", id)).get(10, TimeUnit.SECONDS)
        every("people") {
            context.startActivity(Intent(context, ContactsActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
            check(device.wait(Until.hasObject(By.res(packageName, "person_list_row")), 10_000)) { "the list did not open" }
        }
    }

    private companion object {
        const val ANNA_ID = "d21a63e356374198df8dc5f30f0b4c2087aff4bb43242f8730256d2574ed37f6"
        // The fixed test contact and mailbox relay of ControlUiTest: public data only, never reached.
        const val KEY = "b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69"
        const val RAVI_KEY = "34ccb62d497c118bd4c3f4ccaabec8f4ba71f5d7752a4175889e33a525010e3cd7421f58ab3206b061d48d1480c22e1a7495a9b5f5b540d46edcbc0ebaf9becb"
        val STRANGER = "5e".repeat(32)
        val RAVI_ID: String by lazy {
            NodeController.submit("contact_parse", JSONObject().put("peer", RAVI_KEY)).get(10, TimeUnit.SECONDS)
                .getJSONObject("result").getString("id")
        }
    }
}
