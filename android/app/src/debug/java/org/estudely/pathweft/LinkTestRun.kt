package org.estudely.pathweft

import android.content.Context
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import org.json.JSONObject
import java.io.File
import java.security.SecureRandom
import java.util.UUID

/**
 * The link test that runs now. It lives as long as the app's process; its file is saved every [SAVE_MS], so that a run
 * is not lost when Android ends the app. It ends by itself: see [LinkTestEnd] (E-100).
 */
internal object LinkTestRun {
    /** Not Pathweft's service, so this test and everyday Pathweft do not connect to each other. */
    private val SERVICE = UUID.fromString("7e1f0100-5a7f-4c3b-9d1e-70a7f0e5b001")

    private const val SAVE_MS = 30_000L

    class State(val running: Boolean, val seconds: Long, val total: Int, val up: Int, val phones: Int,
        val lost: Int, val delayMs: Long?, val error: String?,
        val silent: Int = 0, val ended: String? = null)

    private class Session(val limits: BleLinkLimits, val run: Int, val transport: BleTransport,
        val node: LinkTestNode, val record: LinkTestRecord, val startedMs: Long, val thread: HandlerThread) {
        var savedMs = startedMs
        val end = LinkTestEnd(startedMs)
    }

    private var session: Session? = null
    private var lastState = State(false, 0, 0, 0, 0, 0, null, null)

    val running: Boolean @Synchronized get() = session != null

    /** Kept accepted places are more than half, so a phone that comes late still finds one (E-100 simulation). */
    fun limitsFor(total: Int): BleLinkLimits =
        BleLinkLimits.resolve(true, total, if (total <= 4) 2 else total / 2 + 1, 2)
            // The app's guess that the phone takes no more links is recorded, not obeyed: the test is to find out.
            .copy(appliesStackCeiling = false)

    private fun battery(context: Context) = context.getSystemService(BatteryManager::class.java)
        .getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)

    @Synchronized fun start(context: Context, total: Int) {
        if (session != null) return
        val app = context.applicationContext
        val clock = { SystemClock.elapsedRealtime() }
        val limits = limitsFor(total)
        val run = 1 + SecureRandom().nextInt(Int.MAX_VALUE - 1)
        val node = LinkTestNode(run, clock)
        val transport = BleTransport(app, limits = { limits }, connectLocal = { node.connect() }, serviceUuid = SERVICE)
        val thread = HandlerThread("pathweft-link-test").apply { start() }
        val record = LinkTestRecord(run, "${Build.MANUFACTURER} ${Build.MODEL}", Build.VERSION.RELEASE, limits,
            clock(), battery(app))
        val next = Session(limits, run, transport, node, record, clock(), thread)
        try {
            transport.listen(BleStart(BleLinkMode.Protected("link-test"), central = true))
        } catch (failure: Exception) {
            thread.quitSafely()
            transport.stop()
            lastState = State(false, 0, total, 0, 0, 0, null, failure.message ?: "Bluetooth did not start")
            return
        }
        session = next
        val handler = Handler(thread.looper)
        handler.post(object : Runnable {
            override fun run() {
                if (tick(next, app)) handler.postDelayed(this, 1_000)
            }
        })
    }

    private fun tick(current: Session, app: Context): Boolean {
        current.node.tick()
        val due = synchronized(this) { if (session === current) current.end.due(SystemClock.elapsedRealtime()) else null }
        if (due != null) {
            stop(app, due)
            return false
        }
        val state = read(current)
        synchronized(this) {
            if (session !== current) return false
            lastState = state
            val now = SystemClock.elapsedRealtime()
            if (now - current.savedMs >= SAVE_MS) {
                current.savedMs = now
                save(current, app, "not_ended")
            }
        }
        return true
    }

    private fun read(current: Session): State {
        val now = SystemClock.elapsedRealtime()
        val status = current.transport.status()
        val links = status.getJSONArray("links")
        val dialled = (0 until links.length()).count { links.getJSONObject(it).getString("origin") == "dialled" }
        val neighbours = current.node.neighbours()
        val silent = current.node.silentLinks()
        current.record.sample(now, links.length(), dialled, neighbours, silent)
        val recent = current.node.delays().first.takeLast(20).sorted()
        val error = status.opt("error").takeIf { it != JSONObject.NULL } ?: status.getJSONObject("central")
            .opt("error").takeIf { it != JSONObject.NULL }
        return State(true, (now - current.startedMs) / 1000, current.limits.total, links.length(), neighbours.size,
            synchronized(current.node) { current.node.phonesLost },
            recent.getOrNull(recent.size / 2), error?.toString()?.let(BleTrace::clean), silent)
    }

    @Synchronized fun state(): State = lastState

    private fun save(current: Session, app: Context, ended: String) {
        val json = current.record.json(SystemClock.elapsedRealtime(), battery(app), current.node,
            current.transport.trace(), ended)
        val folder = File(app.cacheDir, LinkTestFiles.FOLDER).apply { mkdirs() }
        // Written beside it first, so that a half-written file never takes the place of a whole one.
        val part = File(folder, "part")
        runCatching {
            part.writeText(json.toString())
            part.renameTo(File(folder, "pathweft-link-test-${current.run}.json"))
        }
    }

    @Synchronized fun left() {
        val current = session ?: return
        val now = SystemClock.elapsedRealtime()
        current.end.left(now)
        current.record.left(now)
    }

    @Synchronized fun returned(context: Context) {
        val current = session ?: return
        val now = SystemClock.elapsedRealtime()
        val over = current.end.returned(now)
        if (over == null) current.record.returned(now) else stop(context, over)
    }

    /** Ends the test and writes its file. */
    @Synchronized fun stop(context: Context, why: String) {
        val current = session ?: return
        session = null
        current.thread.quitSafely()
        // Saved before Bluetooth stops, so that the links that stopping closes are not counted as drops.
        save(current, context.applicationContext, why)
        current.transport.stop()
        val last = lastState
        lastState = State(false, last.seconds, last.total, 0, 0, last.lost, last.delayMs, null, ended = why)
    }
}
