package org.estudely.pathweft.mini

import android.content.Context
import java.io.File
import java.security.MessageDigest

/** App-private files for the Table: one small file per key, written atomically. */
class GroupFileStore(context: Context) : Store {
    private val dir = File(context.applicationContext.filesDir, "table_store").apply { mkdirs() }

    private fun file(key: String): File {
        val name = MessageDigest.getInstance("SHA-256").digest(key.toByteArray(Charsets.UTF_8))
            .joinToString("") { "%02x".format(it) }
        return File(dir, "$name.txt")
    }

    @Synchronized
    override fun get(key: String): String? {
        return try {
            val f = file(key)
            if (!f.exists()) null else f.readText(Charsets.UTF_8)
        } catch (_: Exception) {
            null
        }
    }

    @Synchronized
    override fun put(key: String, value: String) {
        val f = file(key)
        val tmp = File(dir, f.name + ".tmp")
        tmp.writeText(value, Charsets.UTF_8)
        if (!tmp.renameTo(f)) {
            f.writeText(value, Charsets.UTF_8)
            tmp.delete()
        }
    }

    @Synchronized
    override fun remove(key: String) {
        try { file(key).delete() } catch (_: Exception) {}
    }
}
