package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class WifiDirectPermissionsTest {
    @Test fun supportedAndTooOldFollowApi33AndFeatureFlag() {
        assertEquals(WifiAwarePermissions.MIN_API, WifiDirectPermissions.MIN_API)
        for (api in 33..37) {
            assertTrue(WifiDirectPermissions.supported(api, hasFeature = true))
            assertFalse(WifiDirectPermissions.tooOld(api, hasFeature = true))
            assertFalse(WifiDirectPermissions.supported(api, hasFeature = false))
            assertFalse(WifiDirectPermissions.tooOld(api, hasFeature = false))
        }
        for (api in 26..32) {
            assertFalse(WifiDirectPermissions.supported(api, hasFeature = true))
            assertTrue(WifiDirectPermissions.tooOld(api, hasFeature = true))
            assertFalse(WifiDirectPermissions.supported(api, hasFeature = false))
            assertFalse(WifiDirectPermissions.tooOld(api, hasFeature = false))
        }
    }

    @Test fun nearbyWifiAskedOnceWhenEitherAwareOrDirectSupportedOnApi33Plus() {
        val expected = listOf(WifiAwarePermissions.NEARBY_WIFI_DEVICES)
        for (api in 33..37) {
            assertEquals(expected, WifiDirectPermissions.nearbyWifi(api, hasAware = true, hasDirect = true))
            assertEquals(expected, WifiDirectPermissions.nearbyWifi(api, hasAware = true, hasDirect = false))
            assertEquals(expected, WifiDirectPermissions.nearbyWifi(api, hasAware = false, hasDirect = true))
            assertTrue(WifiDirectPermissions.nearbyWifi(api, hasAware = false, hasDirect = false).isEmpty())
        }
        for (api in 26..32) {
            for (hasAware in listOf(false, true)) {
                for (hasDirect in listOf(false, true)) {
                    assertTrue(WifiDirectPermissions.nearbyWifi(api, hasAware, hasDirect).isEmpty())
                }
            }
        }
    }
}
