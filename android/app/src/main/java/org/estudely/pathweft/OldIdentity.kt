package org.estudely.pathweft

/** Platform-independent rules for the old single-key identity (identity v2 moved every identity to two keys). */
internal object OldIdentity {
    /** The text the Rust side puts in every error about an old single-key identity file. */
    const val MARKER = "old single-key identity"

    fun isOldIdentityError(message: String?): Boolean = message?.contains(MARKER) == true

    /** The bridge returns the full path of the archive folder; the owner needs only its name. */
    fun folderName(archivedTo: String): String = archivedTo.trimEnd('/').substringAfterLast('/')
}

/** Node IDs of saved contacts, as resolved by the Rust side (Kotlin never derives a node ID itself). */
internal object ContactChoices {
    data class Entry(val key: String, val id: String?, val error: String?)

    /** [usable] have a node ID; [problem] is the first Rust error text among the others, or null. */
    data class Split(val usable: List<Entry>, val problem: String?)

    fun split(entries: List<Entry>): Split =
        Split(entries.filter { it.id != null }, entries.firstOrNull { it.id == null }?.let { it.error ?: "Unusable contact" })
}
