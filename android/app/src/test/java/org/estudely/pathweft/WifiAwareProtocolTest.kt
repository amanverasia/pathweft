package org.estudely.pathweft

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.security.SecureRandom

class WifiAwareProtocolTest {
    private val nonceA = byteArrayOf(0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08)
    private val nonceB = byteArrayOf(0x80.toByte(), 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x09)
    private val attempt = byteArrayOf(0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80.toByte())

    @Test fun ssiRoundTripsAndChecksVersionAndLength() {
        val ssi = WifiAwareProtocol.encodeSsi(nonceA)
        assertEquals(WifiAwareProtocol.SSI_LEN, ssi.size)
        assertArrayEquals(nonceA, WifiAwareProtocol.decodeSsi(ssi))
        assertArrayEquals(nonceA, WifiAwareProtocol.decodeSsi(ssi + byteArrayOf(0x7f)))

        assertNull(WifiAwareProtocol.decodeSsi(ByteArray(8)))
        assertNull(WifiAwareProtocol.decodeSsi(ssi.copyOf().apply { this[0] = 2 }))
    }

    @Test fun unsignedNonceComparisonBreaksTiesAntisymmetrically() {
        // 0x01 < 0x80 when unsigned (signed byte would compare 0x80 < 0x01!).
        assertTrue(WifiAwareProtocol.compareNonces(nonceA, nonceB) < 0)
        assertTrue(WifiAwareProtocol.compareNonces(nonceB, nonceA) > 0)
        assertEquals(0, WifiAwareProtocol.compareNonces(nonceA, nonceA.copyOf()))
        assertTrue(WifiAwareProtocol.shouldInitiate(nonceA, nonceB))
        assertFalse(WifiAwareProtocol.shouldInitiate(nonceB, nonceA))
        assertFalse(WifiAwareProtocol.shouldInitiate(nonceA, nonceA.copyOf()))
    }

    @Test fun setupReqRoundTripsAndRejectsBadFrames() {
        val frame = WifiAwareProtocol.encodeReq(nonceA, nonceB, attempt)
        assertEquals(WifiAwareProtocol.REQ_LEN, frame.size)
        assertEquals(WifiAwareProtocol.SetupReq(nonceA, nonceB, attempt), WifiAwareProtocol.decodeReq(frame))

        assertNull(WifiAwareProtocol.decodeReq(ByteArray(25)))
        assertNull(WifiAwareProtocol.decodeReq(frame + byteArrayOf(0)))
        assertNull(WifiAwareProtocol.decodeReq(frame.copyOf().apply { this[0] = 2 }))
        assertNull(WifiAwareProtocol.decodeReq(frame.copyOf().apply { this[1] = WifiAwareProtocol.TYPE_ACK }))
    }

    @Test fun setupAckRoundTripsAndValidatesPortAndAlphanumericPsk() {
        val psk = "aB34567890XyZ123"
        val frame = WifiAwareProtocol.encodeAck(attempt, nonceB, 49152, psk)
        assertEquals(WifiAwareProtocol.ACK_LEN, frame.size)
        assertEquals(WifiAwareProtocol.SetupAck(attempt, nonceB, 49152, psk), WifiAwareProtocol.decodeAck(frame))

        // Invalid length, version, type.
        assertNull(WifiAwareProtocol.decodeAck(ByteArray(35)))
        assertNull(WifiAwareProtocol.decodeAck(frame + byteArrayOf(0)))
        assertNull(WifiAwareProtocol.decodeAck(frame.copyOf().apply { this[0] = 0 }))
        assertNull(WifiAwareProtocol.decodeAck(frame.copyOf().apply { this[1] = WifiAwareProtocol.TYPE_REQ }))

        // Port 0 rejected.
        assertNull(WifiAwareProtocol.decodeAck(frame.copyOf().apply { this[18] = 0; this[19] = 0 }))

        // Non-alphanumeric PSK rejected in decode and encode.
        assertNull(WifiAwareProtocol.decodeAck(frame.copyOf().apply { this[20] = '-'.code.toByte() }))
        assertNull(WifiAwareProtocol.decodeAck(frame.copyOf().apply { this[35] = 0 }))
        assertThrows(IllegalArgumentException::class.java) {
            WifiAwareProtocol.encodeAck(attempt, nonceB, 0, psk)
        }
        assertThrows(IllegalArgumentException::class.java) {
            WifiAwareProtocol.encodeAck(attempt, nonceB, 65536, psk)
        }
        assertThrows(IllegalArgumentException::class.java) {
            WifiAwareProtocol.encodeAck(attempt, nonceB, 1234, "short")
        }
        assertThrows(IllegalArgumentException::class.java) {
            WifiAwareProtocol.encodeAck(attempt, nonceB, 1234, "aB34567890XyZ12!")
        }
    }

    @Test fun generatePskProducesValidAlphanumericStrings() {
        val random = SecureRandom()
        val first = WifiAwareProtocol.generatePsk(random)
        val second = WifiAwareProtocol.generatePsk(random)
        assertTrue(WifiAwareProtocol.isValidPsk(first))
        assertTrue(WifiAwareProtocol.isValidPsk(second))
        assertNotEquals(first, second)
        assertEquals("0102030405060708", WifiAwareProtocol.toHex(nonceA))
    }

    @Test fun nanPeerMatchingEnforcesLinkLocalExactIpv6AndScopeChecks() {
        val peerBytes = byteArrayOf(0xfe.toByte(), 0x80.toByte(), 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8)
        val otherPeerBytes = byteArrayOf(0xfe.toByte(), 0x80.toByte(), 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 9)
        val globalIpv6Bytes = byteArrayOf(0x20, 0x01, 0x0d, 0xb8.toByte(), 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1)

        val expected = Inet6Address.getByAddress("peer", peerBytes, 3)
        val matchingRemote = Inet6Address.getByAddress("remote", peerBytes, 3)
        val matchingUnscopedExpected = Inet6Address.getByAddress("peer", peerBytes, 0)
        val wrongPeer = Inet6Address.getByAddress("other", otherPeerBytes, 3)
        val wrongScope = Inet6Address.getByAddress("wrongScope", peerBytes, 4)
        val globalIpv6 = Inet6Address.getByAddress("global", globalIpv6Bytes, 3)
        val ipv4 = InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1)) as Inet4Address

        assertTrue(WifiAwareTransport.isMatchingNanPeer(matchingRemote, null, expected, null))
        assertTrue(WifiAwareTransport.isMatchingNanPeer(matchingRemote, null, matchingUnscopedExpected, null))
        assertTrue(WifiAwareTransport.isMatchingNanPeer(matchingRemote, null, expected, "aware_data0", resolvedInterfaceName = "aware_data0"))
        assertFalse(WifiAwareTransport.isMatchingNanPeer(matchingRemote, null, expected, "aware_data0", resolvedInterfaceName = "wlan0"))
        assertFalse(WifiAwareTransport.isMatchingNanPeer(matchingRemote, null, null, null))
        assertFalse(WifiAwareTransport.isMatchingNanPeer(wrongPeer, null, expected, null))
        assertFalse(WifiAwareTransport.isMatchingNanPeer(wrongScope, null, expected, null))
        assertFalse(WifiAwareTransport.isMatchingNanPeer(globalIpv6, null, globalIpv6, null))
        assertFalse(WifiAwareTransport.isMatchingNanPeer(ipv4, null, expected, null))
    }
}
