package org.estudely.pathweft

import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.NotFoundException
import com.google.zxing.ChecksumException
import com.google.zxing.FormatException
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader

/**
 * Finds a Pathweft card (a contact card unless another [prefix] is given, such as a feed card) in one
 * camera frame's luminance (Y) plane.
 * Returns null when no QR code is found or when the QR is not a Pathweft card;
 * the card is then checked strictly by the Rust parser like a pasted card.
 */
class QrFrameDecoder(private val prefix: String = CARD_PREFIX) {
    /** Each Pathweft QR kind keeps its own strict prefix and character ceiling. */
    private val maxChars = when (prefix) {
        FEED_PREFIX -> MAX_FEED_CARD_CHARS
        INVITE_PREFIX -> MAX_INVITE_CARD_CHARS
        GROUP_INVITE_PREFIX -> MAX_GROUP_INVITE_CHARS
        else -> MAX_CARD_CHARS
    }
    private val reader = QRCodeReader()
    private val hints = mapOf(DecodeHintType.TRY_HARDER to true)

    fun decodeCard(luminance: ByteArray, width: Int, height: Int, rowStride: Int = width): String? {
        val source = PlanarYUVLuminanceSource(luminance, rowStride, height, 0, 0, width, height, false)
        val text = try {
            reader.decode(BinaryBitmap(HybridBinarizer(source)), hints).text
        } catch (_: NotFoundException) {
            return null
        } catch (_: ChecksumException) {
            return null
        } catch (_: FormatException) {
            return null
        } finally {
            reader.reset()
        }
        return text.takeIf { it.startsWith(prefix) && it.length <= maxChars }
    }

    companion object {
        const val CARD_PREFIX = "pathweft:contact/"
        const val FEED_PREFIX = "pathweft:feed/"
        const val INVITE_PREFIX = "pathweft:mailbox-invite/"
        /** Longest contact card the Rust parser accepts (identity v2: 128 hex characters of key plus a name). */
        const val MAX_CARD_CHARS = 224
        /** Longest feed card the Rust parser accepts (feed.rs MAX_CARD_CHARS). */
        const val MAX_FEED_CARD_CHARS = 128
        /** Longest mailbox invite card the Rust parser accepts (mailbox_invite.rs MAX_INVITE_CARD_CHARS). */
        const val MAX_INVITE_CARD_CHARS = 264
        /** A group invitation reference (E-7 part 2c step 4) starts with this text, with no separator. */
        const val GROUP_INVITE_PREFIX = "PGI1"
        /**
         * Longest group invitation reference the node decodes: `PGI1` plus the unpadded base64 of 147 bytes
         * (120 of identity, group, offer and expiry, and a 27-byte IPv6 route), `group_invite.rs`
         * `InvitationReference::decode`. A cargo test in `pathweft-android` pins this number to the node.
         */
        const val MAX_GROUP_INVITE_CHARS = 200
    }
}
