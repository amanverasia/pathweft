package org.estudely.pathweft

import android.Manifest
import android.content.Intent
import android.os.Build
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
import org.junit.Assume
import org.junit.Before
import org.junit.Test
import java.io.File

/**
 * Pictures of the place Settings and of the page below it, to compare with the approved design (mine/settings-*.png):
 * day and night, text at 1.3 and 2.0 times its size, and a phone 320 dp wide. Runs only when asked:
 * `am instrument -e class org.estudely.pathweft.SettingsPicturesTest -e pictures 1 …`; the pictures are then in the
 * app's files folder on the phone (`/sdcard/Android/data/<app>/files/pictures`). It changes Android's settings for
 * the time of the run and sets them back.
 */
class SettingsPicturesTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val device = UiDevice.getInstance(instrumentation)
    private val packageName = context.packageName
    private val settings = context.getSharedPreferences("node", 0)
    private var savedSettings: String? = null
    private val folder by lazy { File(context.getExternalFilesDir(null), "pictures").apply { mkdirs() } }

    private fun shell(command: String) = instrumentation.uiAutomation.executeShellCommand(command).close()

    @Before fun prepare() {
        Assume.assumeTrue("only when asked", InstrumentationRegistry.getArguments().getString("pictures") != null)
        savedSettings = settings.getString("settings", null)
        if (Build.VERSION.SDK_INT >= 33) instrumentation.uiAutomation.grantRuntimePermission(packageName, Manifest.permission.POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 37) instrumentation.uiAutomation.grantRuntimePermission(packageName, StartFlow.LOCAL_NETWORK)
        settings.edit().putString("settings", JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray()).put("routes", JSONArray()).toString()).commit()
        Terms.agree(context)
        context.startForegroundService(Intent(context, PathweftService::class.java))
        val deadline = SystemClock.elapsedRealtime() + 20_000
        while (!NodeController.running && SystemClock.elapsedRealtime() < deadline) SystemClock.sleep(100)
    }

    @After fun restore() {
        if (InstrumentationRegistry.getArguments().getString("pictures") == null) return
        shell("cmd uimode night no")
        shell("settings put system font_scale 1.0")
        shell("wm density reset")
        PathweftService.stopForGood(context)
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
    }

    private fun open(page: Class<*>, ready: String) {
        context.startActivity(Intent(context, page).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        device.wait(Until.hasObject(By.res(packageName, ready)), 10_000)
        // The mailbox and the feeds come with the node's next status.
        SystemClock.sleep(2500)
        device.waitForIdle()
    }

    private fun picture(name: String) {
        device.takeScreenshot(File(folder, "$name.png"))
    }

    private fun bottom() {
        if (device.hasObject(By.scrollable(true))) UiScrollable(UiSelector().scrollable(true)).flingToEnd(10)
        SystemClock.sleep(800)
    }

    private fun both(name: String) {
        open(SettingsPlaceActivity::class.java, "settings_list")
        picture(name)
        bottom()
        picture("$name-end")
    }

    @Test fun pictures() {
        for ((night, look) in listOf("no" to "light", "yes" to "dark")) {
            shell("cmd uimode night $night")
            SystemClock.sleep(1500)
            both("settings-$look")
            open(SettingsActivity::class.java, "raw_settings_title")
            picture("raw-$look")
        }
        shell("cmd uimode night no")
        for (scale in listOf("1.3", "2.0")) {
            shell("settings put system font_scale $scale")
            SystemClock.sleep(1500)
            both("settings-font-$scale")
            open(SettingsActivity::class.java, "raw_settings_title")
            picture("raw-font-$scale")
        }
        shell("settings put system font_scale 1.0")
        // A phone 320 dp wide: the same number of pixels, more of them to one dp.
        val width = context.resources.displayMetrics.widthPixels
        shell("wm density ${width * 160 / 320}")
        SystemClock.sleep(2000)
        both("settings-320dp")
        shell("settings put system font_scale 1.3")
        SystemClock.sleep(1500)
        both("settings-320dp-font-1.3")
        open(SettingsActivity::class.java, "raw_settings_title")
        picture("raw-320dp-font-1.3")
    }
}
