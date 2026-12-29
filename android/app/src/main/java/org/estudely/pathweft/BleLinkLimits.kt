package org.estudely.pathweft

/**
 * How many Bluetooth links the phone holds (E-100): [total] places shared by the links it accepts and the links it
 * dials, with some of them kept for each direction so that neither can take all. The one place for these numbers.
 */
internal data class BleLinkLimits(
    val total: Int,
    val keptAccepted: Int,
    val keptDialled: Int,
    /** Whether [BleStackCeiling]'s guess stops dialling. Only the link test says no, and records the guess. */
    val appliesStackCeiling: Boolean = true,
) {
    init {
        require(total in 1..MAX_TOTAL) { "total links must be 1 to $MAX_TOTAL" }
        require(keptAccepted >= 0 && keptDialled >= 0 && keptAccepted + keptDialled <= total) {
            "the kept places must fit in the total"
        }
    }

    /** The most links the phone accepts. */
    val maxAccepted: Int get() = total - keptDialled

    /** The most links the phone dials. */
    val maxDialled: Int get() = total - keptAccepted

    companion object {
        /** Each link is one adapter link of the node, which holds 16 (`MAX_ADAPTER_LINKS`, shared with Direct Wi-Fi). */
        const val MAX_TOTAL = 16

        /** What the app ships with: 6 links, 3 of them kept for each direction (E-100, 0.3.23). */
        val SHIPPED = BleLinkLimits(total = 6, keptAccepted = 3, keptDialled = 3)

        /**
         * The numbers to use. Only a debug build takes the saved test numbers; a release build, a build without saved
         * numbers and numbers that do not fit all give [SHIPPED].
         */
        fun resolve(debug: Boolean, total: Int?, keptAccepted: Int?, keptDialled: Int?): BleLinkLimits {
            if (!debug || total == null) return SHIPPED
            return runCatching {
                BleLinkLimits(total, keptAccepted ?: SHIPPED.keptAccepted, keptDialled ?: SHIPPED.keptDialled)
            }.getOrDefault(SHIPPED)
        }
    }
}
