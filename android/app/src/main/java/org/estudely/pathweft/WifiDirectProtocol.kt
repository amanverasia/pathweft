package org.estudely.pathweft

import java.security.SecureRandom

/**
 * E-80 (D-71): what Wi-Fi Direct phones tell each other before a link. The advertisement is one DNS-SD TXT
 * record (instance [INSTANCE_NAME], type [SERVICE_TYPE]); the preamble is the first 21 bytes a client sends
 * on its TCP connection to the group owner. Only a window nonce, two flags, the would-be group's network name,
 * passphrase and port, and nonce prefixes travel here: no name, node ID, key or message. Nonces are 16
 * lowercase hex characters, so comparing two of them as strings orders them like their unsigned bytes.
 */
internal object WifiDirectProtocol {
    const val INSTANCE_NAME = "pathweft"
    const val SERVICE_TYPE = "_pathweft._tcp"
    const val VERSION = "1"
    const val NONCE_BYTES = 8
    const val NONCE_HEX = 16
    const val PREFIX_HEX = 8
    const val MAX_HOSTING = 3
    const val PASSPHRASE_LEN = 16
    const val NAME_TAG_LEN = 2
    const val NAME_BODY_LEN = 10
    const val MIN_PORT = 49152
    const val MAX_PORT = 65535
    const val PREAMBLE_LEN = 21
    /** A TXT record with more keys or longer values than this is not ours. */
    private const val MAX_KEYS = 16
    private const val MAX_VALUE = 64
    private const val PREAMBLE_VERSION: Byte = 1
    private val MAGIC = byteArrayOf('P'.code.toByte(), 'W'.code.toByte(), 'D'.code.toByte(), 'W'.code.toByte())
    private const val ALNUM = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"

    enum class Role(val wire: String) {
        /** Looking for others; may host or join. */
        LOOKING("i"),
        /** Owns a group with a free place. */
        OWNER_OPEN("g"),
        /** Owns a group without a free place. */
        OWNER_FULL("f"),
    }

    /** What this phone uses for one window (and the group it may own then): new every window. */
    data class Session(val nonce: String, val networkName: String, val passphrase: String, val port: Int) {
        init {
            require(isNonce(nonce)) { "nonce must be $NONCE_HEX lowercase hex characters" }
            require(isNetworkName(networkName)) { "not a Pathweft group network name" }
            require(isPassphrase(passphrase)) { "passphrase must be $PASSPHRASE_LEN letters or digits" }
            require(port in MIN_PORT..MAX_PORT) { "port must be in $MIN_PORT..$MAX_PORT" }
        }

        override fun toString(): String = "Session(nonce=$nonce)"
    }

    /** One phone's advertisement. [hosting] holds nonce prefixes ([prefix]) of the looking phones it is about to host. */
    data class Ad(
        val session: Session,
        val role: Role,
        val aware: Boolean,
        val lan: Boolean,
        val hosting: List<String> = emptyList(),
    ) {
        init {
            require(hosting.size <= MAX_HOSTING && hosting.all(::isPrefix)) { "at most $MAX_HOSTING nonce prefixes" }
        }

        val nonce: String get() = session.nonce

        /** Whether this advertisement says that it is about to host the phone with [nonce]. */
        fun hosts(nonce: String): Boolean = isNonce(nonce) && prefix(nonce) in hosting
    }

    data class Preamble(val clientNonce: String, val ownerNonce: String)

    fun encode(ad: Ad): Map<String, String> {
        val txt = linkedMapOf(
            "v" to VERSION,
            "n" to ad.session.nonce,
            "r" to ad.role.wire,
            "a" to if (ad.aware) "1" else "0",
            "l" to if (ad.lan) "1" else "0",
            "s" to ad.session.networkName,
            "k" to ad.session.passphrase,
            "p" to ad.session.port.toString(),
        )
        if (ad.hosting.isNotEmpty()) txt["h"] = ad.hosting.joinToString(",")
        return txt
    }

    /** The advertisement in a TXT record, or null when the record is not a valid version-1 Pathweft one. */
    fun decode(txt: Map<String, String>?): Ad? {
        if (txt == null || txt.size > MAX_KEYS || txt.values.any { it.length > MAX_VALUE }) return null
        if (txt["v"] != VERSION) return null
        val nonce = txt["n"]?.takeIf(::isNonce) ?: return null
        val role = Role.values().firstOrNull { it.wire == txt["r"] } ?: return null
        val aware = flag(txt["a"]) ?: return null
        val lan = flag(txt["l"]) ?: return null
        val name = txt["s"]?.takeIf(::isNetworkName) ?: return null
        val passphrase = txt["k"]?.takeIf(::isPassphrase) ?: return null
        val port = txt["p"]?.takeIf { it.length in 5..5 && it.all { c -> c in '0'..'9' } }?.toInt()
            ?.takeIf { it in MIN_PORT..MAX_PORT } ?: return null
        val hosting = when (val text = txt["h"]) {
            null -> emptyList()
            else -> text.split(',').takeIf { it.size in 1..MAX_HOSTING && it.all(::isPrefix) } ?: return null
        }
        return Ad(Session(nonce, name, passphrase, port), role, aware, lan, hosting)
    }

    /** Whether a DNS-SD full domain name is our record ("pathweft._pathweft._tcp.local."). */
    fun isOurRecord(fullDomainName: String?): Boolean =
        fullDomainName != null && fullDomainName.lowercase().removeSuffix(".").removeSuffix(".local") ==
            "$INSTANCE_NAME.$SERVICE_TYPE"

    fun newSession(random: SecureRandom): Session = Session(
        nonce = toHex(ByteArray(NONCE_BYTES).also(random::nextBytes)),
        networkName = "DIRECT-" + alnum(random, NAME_TAG_LEN) + "-" + alnum(random, NAME_BODY_LEN),
        passphrase = alnum(random, PASSPHRASE_LEN),
        port = MIN_PORT + random.nextInt(MAX_PORT - MIN_PORT + 1),
    )

    fun isNonce(text: String): Boolean = text.length == NONCE_HEX && text.all { it in '0'..'9' || it in 'a'..'f' }

    fun isPrefix(text: String): Boolean = text.length == PREFIX_HEX && text.all { it in '0'..'9' || it in 'a'..'f' }

    /** A group network name of ours: `DIRECT-` (Android requires `DIRECT-xy`), 2 letters or digits, `-`, 10 more. */
    fun isNetworkName(text: String): Boolean =
        text.length == 7 + NAME_TAG_LEN + 1 + NAME_BODY_LEN && text.startsWith("DIRECT-") &&
            text.substring(7, 7 + NAME_TAG_LEN).all(::isAlnum) && text[7 + NAME_TAG_LEN] == '-' &&
            text.substring(7 + NAME_TAG_LEN + 1).all(::isAlnum)

    fun isPassphrase(text: String): Boolean = text.length == PASSPHRASE_LEN && text.all(::isAlnum)

    fun prefix(nonce: String): String {
        require(isNonce(nonce)) { "not a nonce" }
        return nonce.substring(0, PREFIX_HEX)
    }

    fun encodePreamble(clientNonce: String, ownerNonce: String): ByteArray {
        require(isNonce(clientNonce) && isNonce(ownerNonce) && clientNonce != ownerNonce) { "two different nonces" }
        val out = ByteArray(PREAMBLE_LEN)
        System.arraycopy(MAGIC, 0, out, 0, MAGIC.size)
        out[4] = PREAMBLE_VERSION
        System.arraycopy(fromHex(clientNonce)!!, 0, out, 5, NONCE_BYTES)
        System.arraycopy(fromHex(ownerNonce)!!, 0, out, 5 + NONCE_BYTES, NONCE_BYTES)
        return out
    }

    fun decodePreamble(bytes: ByteArray): Preamble? {
        if (bytes.size != PREAMBLE_LEN) return null
        for (i in MAGIC.indices) if (bytes[i] != MAGIC[i]) return null
        if (bytes[4] != PREAMBLE_VERSION) return null
        val client = toHex(bytes.copyOfRange(5, 5 + NONCE_BYTES))
        val owner = toHex(bytes.copyOfRange(5 + NONCE_BYTES, PREAMBLE_LEN))
        if (client == owner) return null
        return Preamble(client, owner)
    }

    fun toHex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }

    fun fromHex(text: String): ByteArray? {
        if (text.length % 2 != 0 || !text.all { it in '0'..'9' || it in 'a'..'f' }) return null
        return ByteArray(text.length / 2) { i -> text.substring(i * 2, i * 2 + 2).toInt(16).toByte() }
    }

    private fun flag(text: String?): Boolean? = when (text) {
        "1" -> true
        "0" -> false
        else -> null
    }

    private fun isAlnum(c: Char): Boolean = c in '0'..'9' || c in 'A'..'Z' || c in 'a'..'z'

    private fun alnum(random: SecureRandom, length: Int): String =
        String(CharArray(length) { ALNUM[random.nextInt(ALNUM.length)] })
}
