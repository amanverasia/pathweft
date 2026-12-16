package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

/** E-40 step 5: Android 12+ asks for BLUETOOTH_SCAN with the other Nearby devices permissions. */
class BlePermissionsTest {
    @Test fun android12AndLaterAskForConnectAdvertiseAndScan() {
        for (api in 31..37) {
            assertEquals(
                listOf(
                    BlePermissions.CONNECT,
                    BlePermissions.ADVERTISE,
                    BlePermissions.SCAN,
                ),
                BlePermissions.required(api),
            )
        }
        assertEquals("android.permission.BLUETOOTH_SCAN", BlePermissions.SCAN)
        assertEquals("android.permission.BLUETOOTH_CONNECT", BlePermissions.CONNECT)
        assertEquals("android.permission.BLUETOOTH_ADVERTISE", BlePermissions.ADVERTISE)
    }

    @Test fun belowAndroid12NoNearbyDevicesRuntimePermissionIsRequested() {
        for (api in 26..30) {
            assertTrue("API $api asks for no scan/location permission", BlePermissions.required(api).isEmpty())
            assertFalse(BlePermissions.SCAN in BlePermissions.required(api))
        }
    }

    @Test fun scanIsRequestedOnlyWhenTheCentralWillRun() {
        assertFalse(BlePermissions.SCAN in BlePermissions.transport(31, central = false))
        assertEquals(
            listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE),
            BlePermissions.transport(31, central = false),
        )
        assertEquals(
            listOf(BlePermissions.CONNECT, BlePermissions.ADVERTISE, BlePermissions.SCAN),
            BlePermissions.transport(31, central = true),
        )
        assertTrue(BlePermissions.transport(29, central = true).isEmpty())
        assertTrue(BlePermissions.transport(30, central = true).isEmpty())
    }

    @Test fun theCentralNeedsAndroid12() {
        assertFalse(BlePermissions.centralSupported(30))
        assertFalse(BlePermissions.centralSupported(29))
        assertTrue(BlePermissions.centralSupported(31))
        assertTrue(BlePermissions.centralSupported(37))
        assertEquals(31, BlePermissions.CENTRAL_MIN_API)
    }
}
