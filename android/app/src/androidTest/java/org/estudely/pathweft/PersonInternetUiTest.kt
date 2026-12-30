package org.estudely.pathweft

import android.content.Intent
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.BySelector
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.UiObject2
import androidx.test.uiautomator.Until
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/**
 * The internet card on the page of one person (D-95), told what to show through
 * [PersonActivity.pictureInput] as in `PersonPicturesTest`; nothing is set up. compile-only here:
 * the main agent runs these on the emulator.
 */
class PersonInternetUiTest {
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
        val json = JSONObject().put("name", "Android").put("listen", "127.0.0.1:0").put("relay", true)
            .put("contacts", JSONArray().put(KEY)).put("routes", JSONArray())
        settings.edit().putString("settings", json.toString()).commit()
        names.edit().putString("names", JSONObject().put(KEY, "Anna").toString()).commit()
        Terms.agree(context)
        NodeController.initialize(context)
    }

    @After fun putBack() {
        PersonActivity.pictureInput = null
        settings.edit().apply { savedSettings?.let { putString("settings", it) } ?: remove("settings") }.commit()
        names.edit().apply { savedNames?.let { putString("names", it) } ?: remove("names") }.commit()
    }

    private fun find(selector: BySelector): UiObject2 =
        device.wait(Until.findObject(selector), 10_000) ?: error("Missing $selector")

    private fun open(internet: PersonInput.InternetCardInput) {
        PersonActivity.pictureInput = { it.copy(internet = internet) }
        context.startActivity(Intent(context, PersonActivity::class.java)
            .putExtra(PersonActivity.EXTRA_CONTACT, ID).putExtra(PersonActivity.EXTRA_NAME, "Anna")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        find(By.text("Write to Anna"))
    }

    @Test fun activeIsAPlainRowWithStop() {
        open(PersonInput.InternetCardInput("active", enabled = true))
        find(By.text("Internet"))
        find(By.text("On · renews by itself"))
        assertTrue(find(By.text("Stop")).isEnabled)
    }

    @Test fun settingUpHasNoButton() {
        open(PersonInput.InternetCardInput("setting_up", enabled = true))
        find(By.text("Setting up Internet…"))
        find(By.text("Usually a few seconds. Nearby chat works meanwhile."))
        assertFalse(device.hasObject(By.text("Stop")))
    }

    @Test fun notInReachOffersSendInvite() {
        open(PersonInput.InternetCardInput("not_in_reach", enabled = true))
        find(By.text("Also chat over the internet"))
        find(By.text("Sets itself up when you are near each other. Far apart? Send an invite."))
        assertTrue(find(By.text("Send invite")).isEnabled)
    }

    @Test fun stoppedOffersSetUp() {
        open(PersonInput.InternetCardInput("stopped", enabled = true))
        find(By.text("Reaching Anna over the internet is stopped"))
        assertTrue(find(By.text("Set up")).isEnabled)
    }

    @Test fun internetOffOffersTurnOn() {
        open(PersonInput.InternetCardInput(null, enabled = false))
        find(By.text("Also chat over the internet"))
        find(By.text("Turns on Internet in Pathweft first."))
        assertTrue(find(By.text("Turn on")).isEnabled)
    }

    @Test fun sendInviteOpensUnifiedAddPerson() {
        open(PersonInput.InternetCardInput("not_in_reach", enabled = true))
        find(By.text("Send invite")).click()
        find(By.text("Add a person"))
        find(By.res(packageName, "pair_intro"))
    }

    @Test fun waitingForContactNamesThePerson() {
        open(PersonInput.InternetCardInput("waiting_for_contact", enabled = true))
        find(By.text("Sets itself up when Anna turns on Internet and you are near each other. An older Pathweft needs an update first."))
    }

    companion object {
        private const val ID = "d21a63e356374198df8dc5f30f0b4c2087aff4bb43242f8730256d2574ed37f6"
        private const val KEY = "b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69"
    }
}
