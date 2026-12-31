package org.estudely.pathweft

/** Native `pair_status.one_sided` rows and the matching badge state. */
internal object OneSidedMarks {
    fun isOneSided(
        publicKey: String?,
        contactId: String?,
        pairRows: List<OneSidedContact>,
    ): Boolean {
        val key = publicKey?.takeIf { it.isNotEmpty() }
        val id = contactId?.takeIf { it.isNotEmpty() }
        return pairRows.any { row ->
            (key != null && row.publicKey == key) || (id != null && row.contact == id)
        }
    }
}
