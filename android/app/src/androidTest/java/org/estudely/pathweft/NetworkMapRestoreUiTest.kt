package org.estudely.pathweft

import android.content.Intent
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.uiautomator.By
import androidx.test.uiautomator.UiDevice
import androidx.test.uiautomator.Until
import org.junit.Assert.assertTrue
import org.junit.Test

/** Launching the map screen in a clean test without pre-initializing [NodeController] or [PathweftService]. */
class NetworkMapRestoreUiTest {
    @Test fun mapLaunchesWithoutPriorInitialization() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val context = instrumentation.targetContext
        val device = UiDevice.getInstance(instrumentation)
        val packageName = context.packageName
        context.startActivity(Intent(context, NetworkMapActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_map_screen")), 10_000))
        assertTrue(device.wait(Until.hasObject(By.res(packageName, "network_map_view")), 10_000))
    }
}
