package org.estudely.pathweft

import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import org.junit.Assert.*
import org.junit.Test

class QrFrameDecoderTest {
    @Test fun personReportsTheKindFoundInEachFrame() {
        val decoder = QrFrameDecoder.person()
        val contact = QrFrameDecoder.CARD_PREFIX + "2/test"
        val invite = QrFrameDecoder.INVITE_LINK_PREFIX + "a".repeat(500)
        val oldInvite = QrFrameDecoder.OLD_INVITE_PREFIX + "a".repeat(500)
        fun scan(text: String) = decoder.decodeCard(frame(text), 640, 480, 704)?.let(decoder::kindOf)
        assertEquals(ScannerActivity.KIND_CONTACT, scan(contact))
        assertEquals(ScannerActivity.KIND_INTERNET_INVITE, scan(invite))
        // An old invite is scanned only so the app can show the update sentence.
        assertEquals(ScannerActivity.KIND_CONTACT, scan(oldInvite))
    }

    @Test fun personKeepsSeparateLengthLimits() {
        val decoder = QrFrameDecoder.person()
        val contact = QrFrameDecoder.CARD_PREFIX.padEnd(224, 'x')
        val invite = QrFrameDecoder.INVITE_LINK_PREFIX.padEnd(4096, 'x')
        assertTrue(decoder.accepts(contact))
        assertFalse(decoder.accepts(contact + "x"))
        assertTrue(decoder.accepts(invite))
        assertFalse(decoder.accepts(invite + "x"))
    }

    @Test fun personRefusesFeedMailboxAndGroupCodes() {
        val decoder = QrFrameDecoder.person()
        assertFalse(decoder.accepts(QrFrameDecoder.FEED_PREFIX + "test"))
        assertFalse(decoder.accepts(QrFrameDecoder.INVITE_PREFIX + "test"))
        assertFalse(decoder.accepts(QrFrameDecoder.GROUP_INVITE_PREFIX + "test"))
    }

    @Test fun internetInvite() {
        val decoder = QrFrameDecoder.invite()
        val value = QrFrameDecoder.INVITE_LINK_PREFIX + "a".repeat(500)
        assertEquals(value, decoder.decodeCard(frame(value), 640, 480, 704))
        assertTrue(decoder.accepts(value.padEnd(4096)))
        assertFalse(decoder.accepts(value.padEnd(4097)))
        assertFalse(decoder.accepts(card))
        assertFalse(decoder.accepts(QrFrameDecoder.OLD_INVITE_PREFIX + "AQJk"))
    }

    // Cards from real two-key identities (identity v2), checked with `pathweft contact parse`.
    private val card = "pathweft:contact/2/b27ea1fffe635725ef4748e2e990c9ba3be8eb8087443c602a4fbdf43132065e3339ee5bc85e982fc3223a66d9e55b1276e41a94746402ae8531c76cead3eb69/afae/tester"
    /** The longest valid card: 19-character prefix, 128 hex, checksum, and a 32-character name. */
    private val longestCard = "pathweft:contact/2/150903cfc9d9e6c8e61f46b4decca8411340bea509afdc910fbae36cb410b91b3f07d60297b87f4b22d3734ad6bf45a205d09cdf64022477997a1737a3a0709d/de10/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

    /** A grey camera-like frame with the QR drawn at an offset, plus row padding like real camera planes. */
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

    @Test fun decodesAPathweftCardFromAPaddedFrame() {
        assertEquals(card, QrFrameDecoder().decodeCard(frame(card), 640, 480, 704))
    }

    @Test fun ignoresOtherQrCodesAndEmptyFrames() {
        val decoder = QrFrameDecoder()
        assertNull(decoder.decodeCard(frame("https://example.com/not-a-card"), 640, 480, 704))
        assertNull(decoder.decodeCard(ByteArray(704 * 480) { 0x70 }, 640, 480, 704))
        assertNull(decoder.decodeCard(frame("pathweft:contact/" + "x".repeat(300)), 640, 480, 704))
    }

    @Test fun theLongestValidContactCardPassesTheLengthCheck() {
        assertEquals(185, longestCard.length)
        assertEquals(longestCard, QrFrameDecoder().decodeCard(frame(longestCard), 640, 480, 704))
    }

    @Test fun theLengthLimitIs224AndOneCharacterMoreIsRefused() {
        val atLimit = longestCard.padEnd(QrFrameDecoder.MAX_CARD_CHARS, 'x')
        val over = longestCard.padEnd(QrFrameDecoder.MAX_CARD_CHARS + 1, 'x')
        assertEquals(224, atLimit.length)
        assertEquals(225, over.length)
        val decoder = QrFrameDecoder()
        // Both frames are the same kind of QR code, so the refusal comes from the length check and not from decoding.
        assertEquals(atLimit, decoder.decodeCard(frame(atLimit), 640, 480, 704))
        assertNull(decoder.decodeCard(frame(over), 640, 480, 704))
    }

    @Test fun aFeedScannerAcceptsOnlyFeedCards() {
        val feedCard = "pathweft:feed/1/9bac8e2946084555d8867adddc9a9f6aa1d3f1ea6194eabd993b544f809dce29/4892/news"
        assertEquals(128, QrFrameDecoder.MAX_FEED_CARD_CHARS)
        val feeds = QrFrameDecoder(QrFrameDecoder.FEED_PREFIX)
        assertEquals(feedCard, feeds.decodeCard(frame(feedCard), 640, 480, 704))
        assertNull(feeds.decodeCard(frame(card), 640, 480, 704))
        assertNull(QrFrameDecoder().decodeCard(frame(feedCard), 640, 480, 704))
    }

    @Test fun aFeedScannerKeepsItsOwnShorterLimit() {
        val feeds = QrFrameDecoder(QrFrameDecoder.FEED_PREFIX)
        val atLimit = "pathweft:feed/1/".padEnd(QrFrameDecoder.MAX_FEED_CARD_CHARS, 'x')
        assertEquals(atLimit, feeds.decodeCard(frame(atLimit), 640, 480, 704))
        assertNull(feeds.decodeCard(frame(atLimit + "x"), 640, 480, 704))
    }

    @Test fun anInviteScannerDecodesBareAndMaxIpv6InviteCardsAndIsolatesKinds() {
        val bareInvite = "pathweft:mailbox-invite/1/753da42a5923b089e0b38d88aef2af409ee6395c89e854150bc50fca7aa9e73a7975258fc0570a908b0139bdf38b96eb0ee7c08ca510944925a9688a4f4399c0/00112233445566778899aabbccddeeff/0d8b"
        val maxIpv6Invite = "pathweft:mailbox-invite/1/99613abe2ad5339f8b411a9bbe8b4331c8e132a5e2f28acfed27aedb2890d62a64cb5e63657228e649517be529f3780383a5e16bb8625e9a1f39e3144ec2fd35/ffeeddccbbaa99887766554433221100/f8d6/[ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]:65535"
        val invites = QrFrameDecoder(QrFrameDecoder.INVITE_PREFIX)
        assertEquals(264, QrFrameDecoder.MAX_INVITE_CARD_CHARS)
        assertEquals(bareInvite, invites.decodeCard(frame(bareInvite), 640, 480, 704))
        assertEquals(maxIpv6Invite, invites.decodeCard(frame(maxIpv6Invite), 640, 480, 704))
        assertNull(invites.decodeCard(frame(card), 640, 480, 704))
        assertNull(QrFrameDecoder().decodeCard(frame(bareInvite), 640, 480, 704))
        assertNull(QrFrameDecoder(QrFrameDecoder.FEED_PREFIX).decodeCard(frame(bareInvite), 640, 480, 704))
    }

    @Test fun anInviteScannerEnforces264CharLimit() {
        val invites = QrFrameDecoder(QrFrameDecoder.INVITE_PREFIX)
        val atLimit = "pathweft:mailbox-invite/1/".padEnd(QrFrameDecoder.MAX_INVITE_CARD_CHARS, 'x')
        assertEquals(atLimit, invites.decodeCard(frame(atLimit), 640, 480, 704))
        assertNull(invites.decodeCard(frame(atLimit + "x"), 640, 480, 704))
    }
}
