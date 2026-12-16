package org.estudely.pathweft

import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import org.junit.Assert.*
import org.junit.Test

/**
 * The scanner and the paste check for group invitation references (`PGI1`). The three references are real ones
 * the node wrote (shortest, with an IPv4 route, and the longest, with an IPv6 route); a cargo test in
 * `pathweft-android` decodes the same strings with the node's parser and pins the 200-character limit to it.
 */
class GroupInviteReferenceTest {
    private val shortest = "PGI12Ysfq4oDPv6X7-vFqQ_1JMurUA5lt6mphUt0s8zMRGL4ZMgtWTl_BryoIo_X2S03ivVO3rAtQLs9VPZDBXGCMHGwnm7MRPgWthtY5Rl9TihJZROSuDSe0ai7vk0X9zHDZ9e4okpbR469FkPcMEyqZP__________AA"
    private val withIpv4 = "PGI12Ysfq4oDPv6X7-vFqQ_1JMurUA5lt6mphUt0s8zMRGL4ZMgtWTl_BryoIo_X2S03ivVO3rAtQLs9VPZDBXGCMHGwnm7MRPgWthtY5Rl9TihJZROSuDSe0ai7vk0X9zHDad8NfTvaRkWcmKKFZYDEJP__________BMAAAge3mQ"
    private val longest = "PGI12Ysfq4oDPv6X7-vFqQ_1JMurUA5lt6mphUt0s8zMRGL4ZMgtWTl_BryoIo_X2S03ivVO3rAtQLs9VPZDBXGCMHGwnm7MRPgWthtY5Rl9TihJZROSuDSe0ai7vk0X9zHDv7XgR6hMTtSndEnAhct-tv__________Bv__________________________________"
    private val contactCard = "pathweft:contact/2/b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69/afae/tester"

    private fun frame(text: String, width: Int = 640, height: Int = 480, rowStride: Int = 704): ByteArray {
        val matrix = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, 300, 300,
            mapOf(EncodeHintType.ERROR_CORRECTION to ErrorCorrectionLevel.M, EncodeHintType.MARGIN to 4))
        val bytes = ByteArray(rowStride * height) { 0x70 }
        for (y in 0 until height) for (x in 0 until width) {
            val qx = x - 170; val qy = y - 90
            val inside = qx in 0 until matrix.width && qy in 0 until matrix.height
            bytes[y * rowStride + x] = when {
                !inside -> 0x70
                matrix.get(qx, qy) -> 0x10
                else -> 0xE0.toByte()
            }
        }
        return bytes
    }

    @Test fun theLimitIsTheLongestReferenceTheNodeWrites() {
        assertEquals(166, shortest.length)
        assertEquals(174, withIpv4.length)
        assertEquals(200, longest.length)
        assertEquals(200, QrFrameDecoder.MAX_GROUP_INVITE_CHARS)
        assertEquals("PGI1", QrFrameDecoder.GROUP_INVITE_PREFIX)
    }

    @Test fun aGroupInviteScannerDecodesEveryLengthOfReference() {
        val scanner = QrFrameDecoder(QrFrameDecoder.GROUP_INVITE_PREFIX)
        for (text in listOf(shortest, withIpv4, longest)) {
            assertEquals(text, scanner.decodeCard(frame(text), 640, 480, 704))
        }
    }

    @Test fun theScannerRefusesOneCharacterOverTheLimitAndOtherKindsOfCode() {
        val scanner = QrFrameDecoder(QrFrameDecoder.GROUP_INVITE_PREFIX)
        assertNull(scanner.decodeCard(frame(longest + "A"), 640, 480, 704))
        assertNull(scanner.decodeCard(frame(contactCard), 640, 480, 704))
        assertNull(scanner.decodeCard(frame("https://example.com/PGI1"), 640, 480, 704))
        assertNull(scanner.decodeCard(ByteArray(704 * 480) { 0x70 }, 640, 480, 704))
        // The other scanners do not take a reference, so a QR code of one kind is not mistaken for another.
        assertNull(QrFrameDecoder().decodeCard(frame(longest), 640, 480, 704))
        assertNull(QrFrameDecoder(QrFrameDecoder.FEED_PREFIX).decodeCard(frame(shortest), 640, 480, 704))
        assertNull(QrFrameDecoder(QrFrameDecoder.INVITE_PREFIX).decodeCard(frame(shortest), 640, 480, 704))
    }

    @Test fun theLimitAppliesToThePrefixedTextOnly() {
        val scanner = QrFrameDecoder(QrFrameDecoder.GROUP_INVITE_PREFIX)
        val atLimit = "PGI1".padEnd(QrFrameDecoder.MAX_GROUP_INVITE_CHARS, 'x')
        assertEquals(atLimit, scanner.decodeCard(frame(atLimit), 640, 480, 704))
        assertNull(scanner.decodeCard(frame(atLimit + "x"), 640, 480, 704))
    }

    @Test fun pastedReferencesPassTheTextCheckAndBadTextIsRefusedWithAReason() {
        for (text in listOf(shortest, withIpv4, longest, "  $longest\n")) assertNull(GroupInviteReference.problem(text))
        assertEquals(longest, GroupInviteReference.clean("  $longest\n"))
        assertEquals("Paste or scan an invitation reference first.", GroupInviteReference.problem(""))
        assertEquals("Paste or scan an invitation reference first.", GroupInviteReference.problem("   \n"))
        assertEquals("An invitation reference starts with PGI1.", GroupInviteReference.problem(contactCard))
        assertEquals("An invitation reference starts with PGI1.", GroupInviteReference.problem("pgi1abc"))
        assertEquals("An invitation reference has at most 200 characters.", GroupInviteReference.problem(longest + "A"))
        for (bad in listOf("PGI1", "PGI1 abc", "PGI1ab\ncd", "PGI1abc=", "PGI1ab/cd", "PGI1é")) {
            assertEquals(bad,
                "After PGI1 an invitation reference has only letters, digits, - and _.",
                GroupInviteReference.problem(bad))
        }
    }
}
