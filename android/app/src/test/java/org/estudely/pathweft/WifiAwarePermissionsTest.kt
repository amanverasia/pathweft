package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class WifiAwarePermissionsTest {
    @Test fun android13AndLaterWithFeatureRequireNearbyWifiDevicesOnly() {
        for (api in 33..37) {
            assertTrue(WifiAwarePermissions.supported(api, hasFeature = true))
            assertFalse(WifiAwarePermissions.tooOld(api, hasFeature = true))
            assertEquals(listOf(WifiAwarePermissions.NEARBY_WIFI_DEVICES), WifiAwarePermissions.required(api, hasFeature = true))
        }
        assertEquals("android.permission.NEARBY_WIFI_DEVICES", WifiAwarePermissions.NEARBY_WIFI_DEVICES)
        assertEquals(33, WifiAwarePermissions.MIN_API)
    }

    @Test fun belowAndroid13OrWithoutFeatureRequiresNothingAndIsUnsupported() {
        for (api in 26..32) {
            assertFalse(WifiAwarePermissions.supported(api, hasFeature = true))
            assertTrue(WifiAwarePermissions.tooOld(api, hasFeature = true))
            assertTrue(WifiAwarePermissions.required(api, hasFeature = true).isEmpty())
        }
        for (api in 26..37) {
            assertFalse(WifiAwarePermissions.supported(api, hasFeature = false))
            assertFalse(WifiAwarePermissions.tooOld(api, hasFeature = false))
            assertTrue(WifiAwarePermissions.required(api, hasFeature = false).isEmpty())
        }
    }
}
