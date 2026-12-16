package org.estudely.pathweft

import org.junit.Assert.*
import org.junit.Test

/** The same cases as `crates/pathweft-ble/src/lib.rs` (`channel_service_data_...`, `channel_number_round_trips_...`). */
class BleAdvertisementTest {
    private fun bytes(vararg values: Int) = ByteArray(values.size) { values[it].toByte() }

    @Test fun serviceDataIsTwoLittleEndianBytes() {
        assertEquals(128, BleAdvertisement.psmFromServiceData(bytes(0x80, 0)))
        assertEquals(255, BleAdvertisement.psmFromServiceData(bytes(0xff, 0)))
    }

    @Test fun serviceDataRejectsWrongSizeAndReservedValues() {
        for (invalid in listOf(bytes(), bytes(0x80), bytes(0x80, 0, 0), bytes(0x7f, 0), bytes(0, 1))) {
            assertNull(BleAdvertisement.psmFromServiceData(invalid))
        }
        assertNull(BleAdvertisement.psmFromServiceData(null))
    }

    @Test fun channelNumberRoundTripsThroughTheAdvertisedName() {
        assertEquals(192, BleAdvertisement.psmFromName(BleAdvertisement.advertisedName(192)))
        assertEquals("pw-192", BleAdvertisement.advertisedName(192))
        assertNull("fixed or reserved numbers are not dynamic", BleAdvertisement.psmFromName("pw-12"))
        assertNull(BleAdvertisement.psmFromName("macbookairm1"))
        assertTrue(
            "fits beside a 128-bit UUID in one advertisement",
            BleAdvertisement.advertisedName(65535).length <= 8,
        )
    }

    @Test fun nameRangeStartsAt0x80AndIsNotCappedAt0xff() {
        assertNull(BleAdvertisement.psmFromName("pw-127"))
        assertEquals(128, BleAdvertisement.psmFromName("pw-128"))
        assertEquals(256, BleAdvertisement.psmFromName("pw-256"))
        assertEquals(65535, BleAdvertisement.psmFromName("pw-65535"))
        assertNull("does not fit in 16 bits", BleAdvertisement.psmFromName("pw-65536"))
        assertNull(BleAdvertisement.psmFromName("pw-99999999999999999999"))
    }

    @Test fun nameParsingFollowsRustU16Rules() {
        assertEquals("leading zeros are fine", 200, BleAdvertisement.psmFromName("pw-0200"))
        assertEquals("one leading plus is fine", 200, BleAdvertisement.psmFromName("pw-+200"))
        for (invalid in listOf(
            null, "", "pw-", "pw-+", "pw--200", "pw-++200", "pw- 200", "pw-200 ", "pw-2x0", "pw-2.5",
            "PW-200", "pw_200", "xpw-200", "pw-１２８", // fullwidth digits
        )) {
            assertNull("accepted $invalid", BleAdvertisement.psmFromName(invalid))
        }
    }

    @Test fun parsePrefersServiceDataAndFallsBackToTheName() {
        val phone = BleAdvertisement.parse(bytes(0x90, 0), null)
        assertEquals(BleAdvertisement.Parsed(0x90, computer = false), phone)
        val computer = BleAdvertisement.parse(null, "pw-200")
        assertEquals(BleAdvertisement.Parsed(200, computer = true), computer)
        val both = BleAdvertisement.parse(bytes(0x90, 0), "pw-200")
        assertEquals("service data wins", BleAdvertisement.Parsed(0x90, computer = true), both)
    }

    @Test fun parseIgnoresAdvertisersWithoutAUsableNumber() {
        assertNull(BleAdvertisement.parse(null, null))
        assertNull(BleAdvertisement.parse(bytes(0x7f, 0), "pw-12"))
        assertNull(BleAdvertisement.parse(bytes(1, 2, 3), "someone's phone"))
    }
}
