package org.estudely.pathweft

import java.security.SecureRandom

/**
 * E-79 (D-70): tiny fixed-layout wire messages over Wi-Fi Aware discovery frames.
 * Only nonces, attempt IDs, an ephemeral PSK, and the publisher's server port travel here;
 * no node IDs, public keys, or message contents ever leave Protected Links.
 */
internal object WifiAwareProtocol {
    const val SERVICE_NAME = "pathweft"
    const val VERSION: Byte = 1
    const val TYPE_REQ: Byte = 1
    const val TYPE_ACK: Byte = 2
    const val NONCE_LEN = 8
    const val ATTEMPT_LEN = 8
    const val PSK_LEN = 16
    const val SSI_LEN = 9
    const val REQ_LEN = 26
    const val ACK_LEN = 36

    private const val PSK_ALPHABET = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"

    data class SetupReq(
        val initiatorNonce: ByteArray,
        val expectedResponderNonce: ByteArray,
        val attemptId: ByteArray,
    ) {
        override fun equals(other: Any?): Boolean =
            other is SetupReq &&
                initiatorNonce.contentEquals(other.initiatorNonce) &&
                expectedResponderNonce.contentEquals(other.expectedResponderNonce) &&
                attemptId.contentEquals(other.attemptId)

        override fun hashCode(): Int {
            var result = initiatorNonce.contentHashCode()
            result = 31 * result + expectedResponderNonce.contentHashCode()
            result = 31 * result + attemptId.contentHashCode()
            return result
        }
    }

    data class SetupAck(
        val attemptId: ByteArray,
        val responderNonce: ByteArray,
        val port: Int,
        val psk: String,
    ) {
        override fun equals(other: Any?): Boolean =
            other is SetupAck &&
                attemptId.contentEquals(other.attemptId) &&
                responderNonce.contentEquals(other.responderNonce) &&
                port == other.port &&
                psk == other.psk

        override fun hashCode(): Int {
            var result = attemptId.contentHashCode()
            result = 31 * result + responderNonce.contentHashCode()
            result = 31 * result + port
            result = 31 * result + psk.hashCode()
            return result
        }
    }

    fun encodeSsi(nonce: ByteArray): ByteArray {
        require(nonce.size == NONCE_LEN) { "nonce must be $NONCE_LEN bytes" }
        return ByteArray(SSI_LEN).apply {
            this[0] = VERSION
            System.arraycopy(nonce, 0, this, 1, NONCE_LEN)
        }
    }

    fun decodeSsi(bytes: ByteArray): ByteArray? {
        if (bytes.size < SSI_LEN || bytes[0] != VERSION) return null
        return bytes.copyOfRange(1, SSI_LEN)
    }

    fun compareNonces(a: ByteArray, b: ByteArray): Int {
        require(a.size == NONCE_LEN && b.size == NONCE_LEN) { "nonces must be $NONCE_LEN bytes" }
        for (i in 0 until NONCE_LEN) {
            val diff = (a[i].toInt() and 0xff) - (b[i].toInt() and 0xff)
            if (diff != 0) return diff
        }
        return 0
    }

    /** Only the side with the lexicographically smaller unsigned 8-byte nonce initiates setup. */
    fun shouldInitiate(local: ByteArray, remote: ByteArray): Boolean = compareNonces(local, remote) < 0

    fun encodeReq(initiatorNonce: ByteArray, expectedResponderNonce: ByteArray, attemptId: ByteArray): ByteArray {
        require(initiatorNonce.size == NONCE_LEN) { "initiatorNonce must be $NONCE_LEN bytes" }
        require(expectedResponderNonce.size == NONCE_LEN) { "expectedResponderNonce must be $NONCE_LEN bytes" }
        require(attemptId.size == ATTEMPT_LEN) { "attemptId must be $ATTEMPT_LEN bytes" }
        return ByteArray(REQ_LEN).apply {
            this[0] = VERSION
            this[1] = TYPE_REQ
            System.arraycopy(initiatorNonce, 0, this, 2, NONCE_LEN)
            System.arraycopy(expectedResponderNonce, 0, this, 10, NONCE_LEN)
            System.arraycopy(attemptId, 0, this, 18, ATTEMPT_LEN)
        }
    }

    fun decodeReq(bytes: ByteArray): SetupReq? {
        if (bytes.size != REQ_LEN || bytes[0] != VERSION || bytes[1] != TYPE_REQ) return null
        return SetupReq(
            initiatorNonce = bytes.copyOfRange(2, 10),
            expectedResponderNonce = bytes.copyOfRange(10, 18),
            attemptId = bytes.copyOfRange(18, 26),
        )
    }

    fun isValidPsk(psk: String): Boolean =
        psk.length == PSK_LEN && psk.all { it in '0'..'9' || it in 'A'..'Z' || it in 'a'..'z' }

    fun encodeAck(attemptId: ByteArray, responderNonce: ByteArray, port: Int, psk: String): ByteArray {
        require(attemptId.size == ATTEMPT_LEN) { "attemptId must be $ATTEMPT_LEN bytes" }
        require(responderNonce.size == NONCE_LEN) { "responderNonce must be $NONCE_LEN bytes" }
        require(port in 1..65535) { "port must be in 1..65535" }
        require(isValidPsk(psk)) { "psk must be $PSK_LEN alphanumeric ASCII chars" }
        return ByteArray(ACK_LEN).apply {
            this[0] = VERSION
            this[1] = TYPE_ACK
            System.arraycopy(attemptId, 0, this, 2, ATTEMPT_LEN)
            System.arraycopy(responderNonce, 0, this, 10, NONCE_LEN)
            this[18] = ((port ushr 8) and 0xff).toByte()
            this[19] = (port and 0xff).toByte()
            val pskBytes = psk.toByteArray(Charsets.US_ASCII)
            System.arraycopy(pskBytes, 0, this, 20, PSK_LEN)
        }
    }

    fun decodeAck(bytes: ByteArray): SetupAck? {
        if (bytes.size != ACK_LEN || bytes[0] != VERSION || bytes[1] != TYPE_ACK) return null
        val port = ((bytes[18].toInt() and 0xff) shl 8) or (bytes[19].toInt() and 0xff)
        if (port !in 1..65535) return null
        val psk = String(bytes, 20, PSK_LEN, Charsets.US_ASCII)
        if (!isValidPsk(psk)) return null
        return SetupAck(
            attemptId = bytes.copyOfRange(2, 10),
            responderNonce = bytes.copyOfRange(10, 18),
            port = port,
            psk = psk,
        )
    }

    fun generatePsk(random: SecureRandom = SecureRandom()): String {
        val chars = CharArray(PSK_LEN)
        for (i in chars.indices) {
            chars[i] = PSK_ALPHABET[random.nextInt(PSK_ALPHABET.length)]
        }
        return String(chars)
    }

    fun toHex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }
}
