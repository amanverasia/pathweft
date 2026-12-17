package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** E-78: bottom-bar switches are instant in every direction, while in-content shortcuts keep Android's animations. */
class PlacesTest {
    private class FakeHost(override val screenClass: Class<out Activity>) : PlaceHost {
        var started: Pair<Class<out Activity>, Int>? = null
        var finished = false
        var transitionCleared = false
        val events = mutableListOf<String>()

        override fun start(target: Class<out Activity>, flags: Int) {
            started = target to flags
            events += "start"
        }

        override fun finish() {
            finished = true
            events += "finish"
        }

        override fun clearTransition() {
            transitionCleared = true
            events += "clearTransition"
        }
    }

    private val expectedFlags = Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP

    @Test fun barSwitchFromNetworkStartsTargetAndClearsTransitionWithoutFinishing() {
        for (place in listOf(NavBar.Place.CHATS, NavBar.Place.APPS, NavBar.Place.SETTINGS)) {
            val host = FakeHost(MainActivity::class.java)
            Places.open(host, place, fromBar = true)
            assertEquals(Places.screen(place) to expectedFlags, host.started)
            assertFalse(host.finished)
            assertTrue(host.transitionCleared)
            assertEquals(listOf("start", "clearTransition"), host.events)
        }
    }

    @Test fun barSwitchBetweenOtherPlacesFinishesOldPlaceAndClearsTransition() {
        val pairs = listOf(
            InboxActivity::class.java to NavBar.Place.APPS,
            AppApprovalsActivity::class.java to NavBar.Place.SETTINGS,
            SettingsPlaceActivity::class.java to NavBar.Place.CHATS,
        )
        for ((from, place) in pairs) {
            val host = FakeHost(from)
            Places.open(host, place, fromBar = true)
            assertEquals(Places.screen(place) to expectedFlags, host.started)
            assertTrue(host.finished)
            assertTrue(host.transitionCleared)
            assertEquals(listOf("start", "finish", "clearTransition"), host.events)
        }
    }

    @Test fun barSwitchBackToNetworkRevealsNetworkAndClearsTransitionWithoutFinishing() {
        for (from in listOf(InboxActivity::class.java, AppApprovalsActivity::class.java, SettingsPlaceActivity::class.java)) {
            val host = FakeHost(from)
            Places.open(host, NavBar.Place.NETWORK, fromBar = true)
            assertEquals(MainActivity::class.java to expectedFlags, host.started)
            assertFalse(host.finished)
            assertTrue(host.transitionCleared)
            assertEquals(listOf("start", "clearTransition"), host.events)
        }
    }

    @Test fun tappingCurrentPlaceDoesNothing() {
        for (place in NavBar.Place.entries) {
            val host = FakeHost(Places.screen(place))
            Places.open(host, place, fromBar = true)
            assertNull(host.started)
            assertFalse(host.finished)
            assertFalse(host.transitionCleared)
            assertTrue(host.events.isEmpty())
        }
    }

    @Test fun nonBarShortcutsKeepSystemAnimations() {
        val cases = listOf(
            Triple(MainActivity::class.java, NavBar.Place.SETTINGS, false),
            Triple(InboxActivity::class.java, NavBar.Place.NETWORK, false),
            Triple(AppApprovalsActivity::class.java, NavBar.Place.CHATS, true),
        )
        for ((from, place, expectFinish) in cases) {
            val host = FakeHost(from)
            Places.open(host, place)
            assertEquals(Places.screen(place) to expectedFlags, host.started)
            assertEquals(expectFinish, host.finished)
            assertFalse(host.transitionCleared)
        }
    }
}
