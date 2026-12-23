package org.estudely.pathweft

import java.text.Normalizer
import java.util.Locale

/**
 * Platform-independent rules for adding a contact from a card. A pinned key is never replaced:
 * a card whose name matches an existing contact but whose key differs is a different person.
 */
object Contacts {
    sealed class Decision {
        object New : Decision()
        object AlreadyContact : Decision()
        data class NameConflict(val existingKey: String) : Decision()
    }

    /** [contacts] are pinned public keys; [names] maps public key -> label. */
    fun decide(contacts: List<String>, names: Map<String, String>, key: String, name: String?): Decision {
        if (key in contacts) return Decision.AlreadyContact
        val existing = name?.let { similar(contacts, names, key, it) }
        return if (existing != null) Decision.NameConflict(existing) else Decision.New
    }

    /** Contacts after adding [key]; existing keys are kept and never reordered. */
    fun withContact(contacts: List<String>, key: String): List<String> =
        if (key in contacts) contacts else contacts + key

    const val MAX_NAME = 32
    private val CARD_NAME = Regex("[A-Za-z0-9_-]{1,$MAX_NAME}")

    /** The name for the owner's own card. A card allows no spaces, so they become hyphens. */
    fun cardName(typed: String): String = typed.trim().replace(Regex("\\s+"), "-")

    /** The rule the Rust card has. An empty name is left out of the card. */
    fun cardNameAllowed(name: String): Boolean = name.isEmpty() || CARD_NAME.matches(name)

    /** What the owner calls a contact on this phone, or null when nothing readable was typed. */
    fun label(typed: String): String? = FeedText.clean(typed, MAX_NAME).takeIf { it.isNotEmpty() }

    /** The key of another contact with this name or one that looks like it. Someone could pick a friend's name on purpose. */
    fun similar(contacts: List<String>, names: Map<String, String>, key: String, name: String): String? =
        names.entries.firstOrNull { it.key != key && it.key in contacts && look(it.value) == look(name) }?.key

    /** Names that are easily mixed up give the same text: "Alice", "A1ice" and "AL_ICE", "Tamara" and "Tarnara", or "Zoë" and "Zoe". */
    private fun look(name: String): String {
        val text = Normalizer.normalize(FeedText.clean(name, MAX_NAME), Normalizer.Form.NFKD).lowercase(Locale.ROOT)
        val kept = StringBuilder()
        var index = 0
        while (index < text.length) {
            val code = text.codePointAt(index)
            index += Character.charCount(code)
            if (code == ' '.code || code == '-'.code || code == '_'.code || code in 0x0300..0x036F ||
                code in INVISIBLE_LOOK) continue
            kept.appendCodePoint(if (code < 0x10000) SIMILAR[code.toChar()]?.code ?: code else code)
        }
        return kept.toString().replace("rn", "m").replace("vv", "w")
    }

    /** The comparison form of [name] (see [look]); empty when nothing readable remains. */
    fun lookText(name: String): String = look(name)

    /** Whether [name] still has any readable form for [look]: a name made only of invisible marks has none. */
    fun hasLook(name: String): Boolean = look(name).isNotEmpty()

    /** Whether two names give the same comparison form, with a readable form on both sides. */
    fun looksSame(first: String, second: String): Boolean {
        val a = look(first)
        return a.isNotEmpty() && a == look(second)
    }

    /**
     * Marks that must not make names look different: zero-width joiner/non-joiner, the Mongolian vowel
     * separator, braille blank, variation selectors and tag characters. Lookalike letters are not
     * handled here, only these invisible marks.
     */
    private val INVISIBLE_LOOK = setOf(0x200C, 0x200D, 0x180E, 0x2800) +
        (0xFE00..0xFE0F) + (0xE0000..0xE007F)

    private val SIMILAR = mapOf('0' to 'o', '1' to 'l', 'i' to 'l', '5' to 's')

    /** What to do with the verification code. */
    fun codeAdvice(): String =
        "Compare this code with the other person in person or by a voice call, never over Pathweft. " +
            "If any digit differs, do not add the contact."
}
