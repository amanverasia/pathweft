package org.estudely.pathweft.mini

import java.io.File

/** File-per-key store in the app's private files dir; keys are hashed so they are safe filenames. */
class AndroidStore(private val dir: File) : Store {
    init {
        try {
            dir.mkdirs()
        } catch (_: Exception) {
        }
    }

    private fun file(key: String): File =
        File(dir, MiniProtocol.sha256Hex(MiniProtocol.utf8(key)))

    @Synchronized
    override fun get(key: String): String? = try {
        val f = file(key)
        if (f.isFile) f.readText(Charsets.UTF_8) else null
    } catch (_: Exception) {
        null
    }

    @Synchronized
    override fun put(key: String, value: String) {
        try {
            dir.mkdirs()
            val f = file(key)
            val tmp = File(dir, f.name + ".tmp")
            tmp.writeText(value, Charsets.UTF_8)
            if (!tmp.renameTo(f)) {
                f.delete()
                tmp.renameTo(f)
            }
        } catch (_: Exception) {
        }
    }

    @Synchronized
    override fun remove(key: String) {
        try {
            file(key).delete()
        } catch (_: Exception) {
        }
    }
}
