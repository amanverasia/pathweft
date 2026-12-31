package org.estudely.pathweft

import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.NotFoundException
import com.google.zxing.ChecksumException
import com.google.zxing.FormatException
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader

/** Finds an allowed QR code in a camera frame. Rust checks its contents like a pasted card. */
class QrFrameDecoder(private val prefixes: List<String>) {
    constructor(prefix: String = CARD_PREFIX) : this(listOf(prefix))

    private fun maxChars(prefix: String) = when (prefix) {
        INVITE_LINK_PREFIX, OLD_INVITE_PREFIX -> MAX_INTERNET_INVITE_CHARS
        CONTACT_INVITE_PREFIX -> MAX_CONTACT_INVITE_CHARS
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
        return text.takeIf(::accepts)
    }

    internal fun accepts(text: String): Boolean {
        return kindOf(text) != null
    }

    /** A person scan reports the actual kind so the caller can choose the right check. */
    internal fun kindOf(text: String): String? {
        val prefix = prefixes.firstOrNull { text.startsWith(it) && text.length <= maxChars(it) } ?: return null
        return when (prefix) {
            INVITE_LINK_PREFIX -> ScannerActivity.KIND_INTERNET_INVITE
            OLD_INVITE_PREFIX -> ScannerActivity.KIND_CONTACT
            FEED_PREFIX -> ScannerActivity.KIND_FEED
            INVITE_PREFIX -> ScannerActivity.KIND_MAILBOX_INVITE
            GROUP_INVITE_PREFIX -> ScannerActivity.KIND_GROUP_INVITE
            CONTACT_INVITE_PREFIX -> ScannerActivity.KIND_PERSON
            else -> ScannerActivity.KIND_CONTACT
        }
    }

    companion object {
        internal fun person() = QrFrameDecoder(listOf(CARD_PREFIX, OLD_INVITE_PREFIX, INVITE_LINK_PREFIX, CONTACT_INVITE_PREFIX))

        /**
         * The inline Scan tab: reads every Pathweft QR kind so a code of the wrong kind can show the
         * existing plain message instead of silently doing nothing.
         */
        internal fun forAddPerson() = QrFrameDecoder(listOf(
            CARD_PREFIX, OLD_INVITE_PREFIX, INVITE_LINK_PREFIX, CONTACT_INVITE_PREFIX,
            FEED_PREFIX, INVITE_PREFIX, GROUP_INVITE_PREFIX,
        ))

        /** An invite scan: the invite link shown as a QR code by another app. */
        internal fun invite() = QrFrameDecoder(listOf(INVITE_LINK_PREFIX))

        const val MAX_INTERNET_INVITE_CHARS = 4096
        /** The opened end of an invite link (see InviteLink); the full form is checked there, not here. */
        const val INVITE_LINK_PREFIX = "https://pathweft.com/i#"
        /** The old 0.3.26 internet invite token form; recognised only to show the update sentence. */
        const val OLD_INVITE_PREFIX = "pathweft:internet-invite/1/"
        const val CARD_PREFIX = "pathweft:contact/"
        /** Nearby-only invite (E-121). */
        const val CONTACT_INVITE_PREFIX = "pathweft:contact-invite/1/"
        const val MAX_CONTACT_INVITE_CHARS = 512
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
