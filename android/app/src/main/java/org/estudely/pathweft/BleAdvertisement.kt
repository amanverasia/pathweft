package org.estudely.pathweft

/**
 * Reads the channel number (PSM) a Pathweft device advertises. The rules are the ones of
 * `crates/pathweft-ble/src/lib.rs` (`psm_from_service_data`, `psm_from_name`), so the phone reads
 * the same two sources the Linux central reads: service data first, then the name `pw-<number>`.
 * Pure Kotlin, no Android classes, so JVM tests run it.
 */
internal object BleAdvertisement {
    /** Dynamic LE channel numbers start here; lower ones are fixed or reserved. */
    const val MIN_PSM = 0x80
    /** Service data (what a phone advertises) carries a number in 0x80..0xff; names are not capped. */
    const val MAX_SERVICE_DATA_PSM = 0xff
    private const val MAX_U16 = 0xffff
    private const val NAME_PREFIX = "pw-"

    /** What a scan result says: the channel number, and whether it came from a computer's name. */
    data class Parsed(val psm: Int, val computer: Boolean)

    /** The local name a computer advertises for channel `psm` (Rust `advertised_name`). */
    fun advertisedName(psm: Int): String = "$NAME_PREFIX$psm"

    /** Exactly two bytes, little-endian, in 0x80..0xff. Anything else is not a Pathweft number. */
    fun psmFromServiceData(data: ByteArray?): Int? {
        if (data == null || data.size != 2) return null
        val psm = (data[0].toInt() and 0xff) or ((data[1].toInt() and 0xff) shl 8)
        return if (psm in MIN_PSM..MAX_SERVICE_DATA_PSM) psm else null
    }

    /**
     * `pw-` plus a decimal number of at least 0x80 that fits in 16 bits. Like Rust's `u16` parse:
     * ASCII digits only, one leading `+` allowed, no sign `-`, no spaces, leading zeros allowed.
     */
    fun psmFromName(name: String?): Int? {
        if (name == null || !name.startsWith(NAME_PREFIX)) return null
        var digits = name.substring(NAME_PREFIX.length)
        if (digits.startsWith("+")) digits = digits.substring(1)
        if (digits.isEmpty()) return null
        var value = 0
        for (ch in digits) {
            if (ch < '0' || ch > '9') return null
            value = value * 10 + (ch - '0')
            if (value > MAX_U16) return null
        }
        return if (value >= MIN_PSM) value else null
    }

    /**
     * The channel number of one scan result, or null if it is not a usable Pathweft advertiser.
     * Service data wins; a name is the fallback (the Linux order). `computer` is true when the
     * name carries a valid number: phones add no name, and a computer never dials back.
     */
    fun parse(serviceData: ByteArray?, localName: String?): Parsed? {
        val named = psmFromName(localName)
        val psm = psmFromServiceData(serviceData) ?: named ?: return null
        return Parsed(psm, computer = named != null)
    }
}
