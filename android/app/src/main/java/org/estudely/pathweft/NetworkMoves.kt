package org.estudely.pathweft

import android.content.res.Resources
import org.json.JSONObject

internal enum class MoveDir {
    OUT,
    IN;

    companion object {
        fun parse(raw: String?): MoveDir? = when (raw) {
            "out" -> OUT
            "in" -> IN
            else -> null
        }
    }
}

internal enum class MoveOver {
    BLUETOOTH,
    LAN,
    DIRECT_WIFI,
    INTERNET,
    OTHER,
    FIXED,
    MAILBOX;

    companion object {
        fun parse(raw: String?): MoveOver? = when (raw) {
            "bluetooth" -> BLUETOOTH
            "lan" -> LAN
            "direct_wifi" -> DIRECT_WIFI
            "internet" -> INTERNET
            "other" -> OTHER
            "fixed" -> FIXED
            "mailbox" -> MAILBOX
            else -> null
        }
    }
}

internal data class NetworkMove(
    val atMs: Long,
    val contact: String,
    val dir: MoveDir,
    val over: MoveOver? = null,
    val test: Boolean = false,
)

internal enum class MoveMsg {
    OUT,
    OUT_UNKNOWN,
    IN,
    TEST_OUT,
    TEST_OUT_UNKNOWN,
    TEST_IN,
    OVER_BLUETOOTH,
    OVER_LAN,
    OVER_DIRECT_WIFI,
    OVER_INTERNET,
    OVER_OTHER,
    OVER_FIXED,
    OVER_MAILBOX,
}

internal interface MoveTexts {
    fun text(id: MoveMsg, vararg args: Any): String
}

internal val MOVE_STRINGS: Map<MoveMsg, Int> = mapOf(
    MoveMsg.OUT to R.string.network_moves_out,
    MoveMsg.OUT_UNKNOWN to R.string.network_moves_out_unknown,
    MoveMsg.IN to R.string.network_moves_in,
    MoveMsg.TEST_OUT to R.string.network_moves_test_out,
    MoveMsg.TEST_OUT_UNKNOWN to R.string.network_moves_test_out_unknown,
    MoveMsg.TEST_IN to R.string.network_moves_test_in,
    MoveMsg.OVER_BLUETOOTH to R.string.network_moves_over_bluetooth,
    MoveMsg.OVER_LAN to R.string.network_moves_over_lan,
    MoveMsg.OVER_DIRECT_WIFI to R.string.network_moves_over_direct_wifi,
    MoveMsg.OVER_INTERNET to R.string.network_moves_over_internet,
    MoveMsg.OVER_OTHER to R.string.network_moves_over_other,
    MoveMsg.OVER_FIXED to R.string.network_moves_over_fixed,
    MoveMsg.OVER_MAILBOX to R.string.network_moves_over_mailbox,
)

internal class MoveResourceTexts(private val resources: Resources) : MoveTexts {
    override fun text(id: MoveMsg, vararg args: Any): String =
        resources.getString(MOVE_STRINGS.getValue(id), *args)
}

internal data class MoveUpdate(
    val dots: List<NetworkMove>,
    val latest: NetworkMove?,
    val text: String?,
    /** [latest] was in no answer before this one. */
    val isNew: Boolean = false,
)

/**
 * Tracks movement rows seen across polls so each event runs at most once, even across
 * screen recreation, blocked/unblocked contacts, 20-row eviction, or a backwards clock.
 */
internal class MoveTracker(initialSeenOldestFirst: List<NetworkMove> = emptyList()) {
    companion object {
        const val MAX_AGE_MS = 5_000L
        const val MAX_SEEN = 64
        /** A mailbox is not the person, and nobody knows the way of a fixed address: never a dot. */
        val WORDS_ONLY = setOf(MoveOver.FIXED, MoveOver.MAILBOX)

        fun isFresh(move: NetworkMove, nowMs: Long): Boolean =
            move.atMs <= nowMs && nowMs - move.atMs < MAX_AGE_MS
    }

    private var seen: List<NetworkMove> = initialSeenOldestFirst.takeLast(MAX_SEEN)

    @Synchronized
    fun snapshot(): List<NetworkMove> = seen.toList()

    @Synchronized
    fun update(
        moves: List<NetworkMove>,
        nowMs: Long,
        animationsOn: Boolean,
        name: (String) -> String,
        texts: MoveTexts,
    ): MoveUpdate {
        val incoming = moves.asReversed()
        val merged = mutableListOf<NetworkMove>()
        val pending = mutableListOf<NetworkMove>()
        var seenIdx = 0
        for (item in incoming) {
            var found = -1
            for (i in seenIdx until seen.size) {
                if (seen[i] == item) {
                    found = i
                    break
                }
            }
            if (found >= 0) {
                merged.addAll(seen.subList(seenIdx, found))
                merged.addAll(pending)
                merged.add(seen[found])
                pending.clear()
                seenIdx = found + 1
            } else {
                pending.add(item)
            }
        }
        merged.addAll(seen.subList(seenIdx, seen.size))
        val fresh = pending.toList()
        merged.addAll(fresh)
        seen = merged.takeLast(MAX_SEEN)

        val latest = moves.firstOrNull()
        val text = latest?.let { NetworkMoves.describe(it, name, texts) }
        val eligible = if (animationsOn) {
            fresh.filter { it.over != null && it.over !in WORDS_ONLY && isFresh(it, nowMs) }
        } else {
            emptyList()
        }
        val dots = when (val last = eligible.lastOrNull()) {
            null -> emptyList()
            else -> if (last.dir == MoveDir.IN) {
                val preceding = eligible.dropLast(1)
                val lastOut = preceding.lastOrNull { it.dir == MoveDir.OUT && it.contact == last.contact }
                    ?: preceding.lastOrNull { it.dir == MoveDir.OUT }
                listOfNotNull(lastOut, last)
            } else {
                listOf(last)
            }
        }
        return MoveUpdate(dots, latest, text, isNew = fresh.isNotEmpty() && fresh.last() === latest)
    }
}

internal object NetworkMoves {
    const val MAX_AGE_MS = MoveTracker.MAX_AGE_MS
    val shared = MoveTracker()

    fun parse(json: JSONObject?): List<NetworkMove> {
        val array = json?.optJSONArray("moves") ?: return emptyList()
        val result = ArrayList<NetworkMove>(array.length())
        for (i in 0 until array.length()) {
            val row = array.optJSONObject(i) ?: continue
            val atMs = (row.opt("at_ms") as? Number)
                ?.takeIf { it is Int || it is Long }
                ?.toLong()
                ?.takeIf { it >= 0L }
                ?: continue
            val contact = (row.opt("contact") as? String)?.takeIf { it.isNotBlank() } ?: continue
            val dir = MoveDir.parse(row.opt("dir") as? String) ?: continue
            val over = MoveOver.parse(row.opt("over") as? String)
            val test = row.opt("test") == true
            result.add(NetworkMove(atMs, contact, dir, over, test))
        }
        return result
    }

    fun overText(over: MoveOver, texts: MoveTexts): String = texts.text(
        when (over) {
            MoveOver.BLUETOOTH -> MoveMsg.OVER_BLUETOOTH
            MoveOver.LAN -> MoveMsg.OVER_LAN
            MoveOver.DIRECT_WIFI -> MoveMsg.OVER_DIRECT_WIFI
            MoveOver.INTERNET -> MoveMsg.OVER_INTERNET
            MoveOver.OTHER -> MoveMsg.OVER_OTHER
            MoveOver.FIXED -> MoveMsg.OVER_FIXED
            MoveOver.MAILBOX -> MoveMsg.OVER_MAILBOX
        },
    )

    fun describe(move: NetworkMove, name: (String) -> String, texts: MoveTexts): String {
        val who = name(move.contact).takeIf { it.isNotBlank() } ?: SavedMessages.shortId(move.contact)
        return when (move.dir) {
            MoveDir.OUT -> if (move.over != null) {
                texts.text(if (move.test) MoveMsg.TEST_OUT else MoveMsg.OUT, who, overText(move.over, texts))
            } else {
                texts.text(if (move.test) MoveMsg.TEST_OUT_UNKNOWN else MoveMsg.OUT_UNKNOWN, who)
            }
            MoveDir.IN -> texts.text(if (move.test) MoveMsg.TEST_IN else MoveMsg.IN, who)
        }
    }
}
