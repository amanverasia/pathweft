package org.estudely.pathweft.mini

/** Small key-value storage; the Android store keeps one file per key, tests keep a map. */
interface Store {
    fun get(key: String): String?
    fun put(key: String, value: String)
    fun remove(key: String)
}

class MemoryStore : Store {
    private val map = HashMap<String, String>()
    @Synchronized override fun get(key: String): String? = map[key]
    @Synchronized override fun put(key: String, value: String) { map[key] = value }
    @Synchronized override fun remove(key: String) { map.remove(key) }
    @Synchronized fun snapshot(): Map<String, String> = HashMap(map)
}
