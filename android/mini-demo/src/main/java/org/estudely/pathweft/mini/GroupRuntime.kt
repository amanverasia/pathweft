package org.estudely.pathweft.mini

import android.content.Context
import android.content.Intent
import org.estudely.pathweft.client.PathweftClient
import org.estudely.pathweft.client.PathweftClientOptions
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit

/**
 * Process-wide Table runtime: one [GroupSync] over the app's files and the real Pathweft library,
 * ticked every 500 ms on a background thread (never the main thread: library calls block there).
 */
object GroupRuntime {
    @Volatile private var app: Context? = null
    @Volatile private var sync: GroupSync? = null
    @Volatile private var ticker: ScheduledExecutorService? = null

    fun get(context: Context): GroupSync {
        app = context.applicationContext
        sync?.let { return it }
        synchronized(this) {
            sync?.let { return it }
            val ctx = context.applicationContext
            val client = PathweftClient.create(ctx, PathweftClientOptions(allowDebugBuild = BuildConfig.DEBUG))
            val builtins = loadBuiltins(ctx)
            val s = GroupSync(GroupFileStore(ctx), PathweftGroupLink(client), builtins)
            sync = s
            GroupPageRouter.install(s)
            val ex = Executors.newSingleThreadScheduledExecutor { r ->
                Thread(r, "table-tick").apply { isDaemon = true }
            }
            ex.scheduleWithFixedDelay({ try { s.tick() } catch (_: Exception) {} }, 250, 500, TimeUnit.MILLISECONDS)
            ticker = ex
            return s
        }
    }

    fun host(group: String, pageId: String): GroupPageHost? = sync?.hostFor(group, pageId)

    fun currentSync(): GroupSync? = sync

    fun reloadBuiltins(context: Context): List<BuiltinPage> = loadBuiltins(context.applicationContext)

    // Only pages written for a table group are offered at a table. Chess, tic-tac-toe, hello,
    // dots and poll are two-phone pages (poll asks "two phones"), so they stay out of the Table list.
    private val GROUP_PAGES = setOf("draw", "quiz", "bill", "board", "trek")

    private fun loadBuiltins(context: Context): List<BuiltinPage> {
        val out = ArrayList<BuiltinPage>()
        val names = try { context.assets.list("pages") ?: emptyArray() } catch (_: Exception) { emptyArray() }
        for (name in names.sorted()) {
            if (!name.endsWith(".html")) continue
            val id = name.removeSuffix(".html")
            if (!MiniProtocol.isValidPageId(id) || id !in GROUP_PAGES) continue
            val html = try { context.assets.open("pages/$name").use { it.readBytes() } } catch (_: Exception) { continue }
            val title = PageHtml.title(html) ?: id.replaceFirstChar { it.uppercase() }
            out.add(BuiltinPage(id, title.take(60), "#254f43", html))
        }
        return out
    }
}

/** Routes PageViewActivity to a group page host while keeping any contact-scope factory (MVP 1). */
object GroupPageRouter {
    const val EXTRA_SCOPE = "mini_scope"
    const val EXTRA_GROUP = "mini_group"
    const val EXTRA_PAGE = "mini_page"
    const val SCOPE_GROUP = "group"

    @Volatile private var installed: ((Intent) -> PageHost?)? = null

    @Synchronized
    fun install(sync: GroupSync) {
        val current = PageHosts.factory
        if (current === installed) return
        val previous = current
        val lambda: (Intent) -> PageHost? = { intent ->
            if (intent.getStringExtra(EXTRA_SCOPE) == SCOPE_GROUP) {
                val group = intent.getStringExtra(EXTRA_GROUP)
                val page = intent.getStringExtra(EXTRA_PAGE)
                if (group != null && page != null) sync.hostFor(group, page) else null
            } else previous?.invoke(intent)
        }
        PageHosts.factory = lambda
        installed = lambda
    }

    fun install() {
        val s = GroupRuntime.currentSync() ?: return
        install(s)
    }

    fun open(context: Context, group: String, pageId: String) {
        val s = GroupRuntime.get(context)
        install(s)
        PageHosts.open(context) {
            putExtra(EXTRA_SCOPE, SCOPE_GROUP)
            putExtra(EXTRA_GROUP, group)
            putExtra(EXTRA_PAGE, pageId)
        }
    }
}
