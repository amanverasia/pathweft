package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.io.Closeable
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.thread

/** JVM tests of the E-40 central core with a fake scanner, connector, clock and scheduler. */
class BleCentralTest {
    private val dialled = BleLinkBudgets.Origin.DIALLED
    private val accepted = BleLinkBudgets.Origin.ACCEPTED

    private class FakeClock(start: Long = 0L) {
        @Volatile var now: Long = start
    }

    /** Schedules callbacks by fake time; callbacks never run while this scheduler's lock is held. */
    private class FakeScheduler(private val clock: FakeClock) : BleScheduler {
        private class Entry(val dueMs: Long, val delayMs: Long, val task: () -> Unit) {
            @Volatile var cancelled = false
            var active = true
        }

        private val lock = ReentrantLock()
        private val changed = lock.newCondition()
        private val entries = mutableListOf<Entry>()
        private val delayList = mutableListOf<Long>()
        private val pendingByDelay = mutableMapOf<Long, Int>()
        private val maxPendingByDelay = mutableMapOf<Long, Int>()

        private fun <T> locked(block: () -> T): T {
            lock.lock()
            try {
                return block()
            } finally {
                lock.unlock()
            }
        }

        val delays: List<Long> get() = locked { delayList.toList() }

        fun pending(delayMs: Long): Int = locked { pendingByDelay[delayMs] ?: 0 }

        fun maxPending(delayMs: Long): Int = locked { maxPendingByDelay[delayMs] ?: 0 }

        private fun notePending(delayMs: Long) {
            val count = (pendingByDelay[delayMs] ?: 0) + 1
            pendingByDelay[delayMs] = count
            if (count > (maxPendingByDelay[delayMs] ?: 0)) maxPendingByDelay[delayMs] = count
        }

        private fun clearPending(delayMs: Long) {
            val count = pendingByDelay[delayMs] ?: 0
            if (count <= 1) pendingByDelay.remove(delayMs) else pendingByDelay[delayMs] = count - 1
        }

        override fun schedule(delayMs: Long, task: () -> Unit): Closeable {
            val entry = locked {
                delayList.add(delayMs)
                Entry(clock.now + maxOf(0L, delayMs), delayMs, task).also {
                    entries.add(it)
                    notePending(delayMs)
                    changed.signalAll()
                }
            }
            return Closeable {
                locked {
                    if (entry.active) {
                        entry.active = false
                        entry.cancelled = true
                        clearPending(entry.delayMs)
                    }
                }
            }
        }

        fun awaitDelay(delayMs: Long, timeoutMs: Long = 3000L) {
            lock.lock()
            try {
                val deadline = System.nanoTime() + timeoutMs * 1_000_000L
                while (!delayList.contains(delayMs)) {
                    val remaining = deadline - System.nanoTime()
                    if (remaining <= 0) {
                        throw AssertionError("Timed out waiting for scheduled delay $delayMs; had $delayList")
                    }
                    changed.awaitNanos(remaining)
                }
            } finally {
                lock.unlock()
            }
        }

        fun advanceTo(targetMs: Long) {
            var guard = 0
            while (true) {
                check(++guard < 10_000) { "Scheduler keeps waking itself" }
                val next = takeNext(targetMs) ?: break
                if (next.cancelled) continue
                if (next.dueMs > clock.now) clock.now = next.dueMs
                next.task()
            }
            if (targetMs > clock.now) clock.now = targetMs
        }

        private fun takeNext(targetMs: Long): Entry? = locked {
            val next = entries.filter { !it.cancelled && it.dueMs <= targetMs }
                .minByOrNull { it.dueMs }
            if (next == null) {
                null
            } else {
                entries.remove(next)
                if (next.active) {
                    next.active = false
                    clearPending(next.delayMs)
                }
                next
            }
        }
    }

    private class FakeScanner : BleScanner {
        override var onSighting: ((BleSighting) -> Unit)? = null
        override var onFailure: ((Int) -> Unit)? = null
        private val lock = ReentrantLock()
        private val changed = lock.newCondition()
        private val calls = mutableListOf<String>()

        override fun start(mode: BleScanMode) {
            lock.lock()
            try {
                calls.add("start ${mode.name}")
                changed.signalAll()
            } finally {
                lock.unlock()
            }
        }

        override fun stop() {
            lock.lock()
            try {
                calls.add("stop")
                changed.signalAll()
            } finally {
                lock.unlock()
            }
        }

        fun snapshot(): List<String> {
            lock.lock()
            try {
                return calls.toList()
            } finally {
                lock.unlock()
            }
        }

        fun awaitCalls(what: String, timeoutMs: Long = 3000L, predicate: (List<String>) -> Boolean): List<String> {
            lock.lock()
            try {
                val deadline = System.nanoTime() + timeoutMs * 1_000_000L
                while (!predicate(calls)) {
                    val remaining = deadline - System.nanoTime()
                    if (remaining <= 0) throw AssertionError("Timed out waiting for $what; calls=$calls")
                    changed.awaitNanos(remaining)
                }
                return calls.toList()
            } finally {
                lock.unlock()
            }
        }

        fun sighting(sighting: BleSighting) {
            onSighting?.invoke(sighting)
        }
    }

    private class FakeConnector : BleL2capConnector {
        val opened = CopyOnWriteArrayList<Pair<String, Int>>()
        @Volatile var onOpen: ((String, Int) -> BleRadioSocket)? = null

        override fun open(address: String, psm: Int): BleRadioSocket {
            opened.add(address to psm)
            val action = onOpen ?: throw IOException("no fake peer")
            return action(address, psm)
        }
    }

    private class FakeRadioSocket(
        override val address: String,
        private val radio: Socket,
        private val onConnect: (FakeRadioSocket) -> Unit = { _ -> },
        private val onClose: (FakeRadioSocket) -> Unit = { _ -> },
    ) : BleRadioSocket {
        val closed = AtomicBoolean(false)
        val closeCalls = AtomicInteger(0)
        override val inputStream: InputStream get() = radio.getInputStream()
        override val outputStream: OutputStream get() = radio.getOutputStream()
        override fun connect() = onConnect(this)
        override fun close() {
            closed.set(true)
            closeCalls.incrementAndGet()
            onClose(this)
            runCatching { radio.close() }
        }
    }

    private class FakeDialer : BleDialer {
        val calls = CopyOnWriteArrayList<Pair<String, Int>>()
        val cancels = AtomicInteger(0)
        @Volatile var lastCallback: ((BleDialResult) -> Unit)? = null

        override fun dial(address: String, psm: Int, callback: (BleDialResult) -> Unit) {
            calls.add(address to psm)
            lastCallback = callback
        }

        override fun cancel() {
            cancels.incrementAndGet()
        }
    }

    private class Rig(
        connectLocal: ((String) -> RawPipeStream)? = null,
        dialerOverride: BleDialer? = null,
        limits: BleLinkLimits = BleLinkLimits.SHIPPED,
    ) {
        val lock = Any()
        val clock = FakeClock()
        val scheduler = FakeScheduler(clock)
        val host = BleLinkHost(
            lock = lock,
            connectLocal = connectLocal ?: { _: String -> throw IOException("no adapter socket") },
            limits = limits,
        )
        val scanner = FakeScanner()
        val connector = FakeConnector()
        val dialer: BleDialer = dialerOverride
            ?: BleL2capDialer(connector, scheduler, BleL2capDialer.DIAL_TIMEOUT_MS)
        var central: BleCentral = newCentral()
            private set

        init {
            host.setCentral(central)
        }

        fun newCentral(scanner: FakeScanner = this.scanner, dialer: BleDialer = this.dialer): BleCentral =
            BleCentral(
                ownPsm = 0x90,
                linkTable = host.table,
                budgets = host.budgets,
                adapterSocketPath = "fake-adapter.sock",
                scanner = scanner,
                dialer = dialer,
                scheduler = scheduler,
                clock = { clock.now },
                randomDelayMs = { minMs, _ -> minMs },
                scanStartHistory = host.scanStartHistory,
                lock = lock,
                trace = host.trace,
            )

        fun restartCentral(scanner: FakeScanner = this.scanner, dialer: BleDialer = this.dialer): BleCentral {
            val replacement = newCentral(scanner, dialer)
            central = replacement
            host.setCentral(replacement)
            return replacement
        }
    }

    /** E-100: a phone whose own Bluetooth takes no more than the five links it has. */
    @Test fun aPhoneThatRefusesMoreLinksIsNotDialledIntoForEver() {
        val dialer = FakeDialer()
        val rig = Rig(dialerOverride = dialer, limits = BleLinkLimits(8, 2, 2))
        repeat(5) { assertNotNull(rig.host.budgets.claim(accepted)) }
        try {
            rig.central.start()
            var answered = 0
            fun run(untilMs: Long) {
                while (rig.clock.now < untilMs) {
                    rig.scanner.sighting(computer("AA:AA:AA:AA:AA:01", 0xa0))
                    rig.scanner.sighting(computer("AA:AA:AA:AA:AA:02", 0xa1))
                    if (dialer.calls.size > answered) {
                        answered = dialer.calls.size
                        dialer.lastCallback!!(BleDialResult.Failed("no resources"))
                    }
                    rig.scheduler.advanceTo(rig.clock.now + 1_000)
                }
            }
            run(120_000)
            assertEquals(5, rig.central.status().stackCeiling)
            val tried = dialer.calls.size
            assertTrue("$tried dials", tried in 3..6)
            run(250_000)
            assertEquals("nothing is dialled during the pause", tried, dialer.calls.size)
            assertFalse("and nothing is looked for", rig.central.status().scanning)
            run(600_000)
            assertTrue("it tries again later", dialer.calls.size > tried)
            assertTrue("but not in a loop: ${dialer.calls.size}", dialer.calls.size <= tried + 6)
        } finally {
            rig.host.shutdown()
        }
    }

    /** E-100 review F3: the link test writes the guess down and goes on dialling. */
    @Test fun theLinkTestRecordsTheStackGuessAndGoesOnDialling() {
        val dialer = FakeDialer()
        val rig = Rig(dialerOverride = dialer, limits = BleLinkLimits(8, 2, 2, appliesStackCeiling = false))
        repeat(5) { assertNotNull(rig.host.budgets.claim(accepted)) }
        try {
            rig.central.start()
            var answered = 0
            fun run(untilMs: Long) {
                while (rig.clock.now < untilMs) {
                    rig.scanner.sighting(computer("AA:AA:AA:AA:AA:01", 0xa0))
                    rig.scanner.sighting(computer("AA:AA:AA:AA:AA:02", 0xa1))
                    if (dialer.calls.size > answered) {
                        answered = dialer.calls.size
                        dialer.lastCallback!!(BleDialResult.Failed("no resources"))
                    }
                    rig.scheduler.advanceTo(rig.clock.now + 1_000)
                }
            }
            run(120_000)
            val tried = dialer.calls.size
            run(250_000) // inside the pause that the shipped app would make
            assertTrue("dialling goes on: $tried, then ${dialer.calls.size}", dialer.calls.size > tried)
            assertTrue(rig.host.trace.json().getJSONObject("counts").optInt("stack_ceiling") >= 1)
        } finally {
            rig.host.shutdown()
        }
    }

    private fun loopbackPair(): Pair<Socket, Socket> {
        ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { server ->
            val peer = Socket("127.0.0.1", server.localPort)
            val radio = server.accept()
            return peer to radio
        }
    }

    private fun socketPipe(socket: Socket): RawPipeStream = object : RawPipeStream {
        override val inputStream: InputStream = socket.getInputStream()
        override val outputStream: OutputStream = socket.getOutputStream()
        override fun shutdownOutput() {
            runCatching { socket.shutdownOutput() }
        }
        override fun close() {
            runCatching { socket.close() }
        }
    }

    private fun readAttachJson(input: InputStream): JSONObject {
        val data = DataInputStream(input)
        val len = data.readInt()
        assertTrue(len in 1..BleRawPipeBridge.MAX_ATTACH_HEADER_BYTES)
        val body = ByteArray(len)
        data.readFully(body)
        return JSONObject(String(body, Charsets.UTF_8))
    }

    private fun computer(address: String = "AA:BB:CC:DD:EE:FF", psm: Int = 0xa0) =
        BleSighting(address, psm, computer = true)

    private fun adapterPipe(adapter: ServerSocket): (String) -> RawPipeStream = { _ ->
        socketPipe(Socket("127.0.0.1", adapter.localPort).apply { soTimeout = 0 })
    }

    @Test fun dialledLinkAttachesWithInitiatorRoleSlotAndNoPinnedPeer() {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { adapter ->
            adapter.soTimeout = 4000
            val paths = CopyOnWriteArrayList<String>()
            val (peer, radio) = loopbackPair()
            val rig = Rig(connectLocal = { path ->
                paths.add(path)
                socketPipe(Socket("127.0.0.1", adapter.localPort).apply { soTimeout = 0 })
            })
            try {
                val fake = FakeRadioSocket("AA:BB:CC:DD:EE:FF", radio)
                rig.connector.onOpen = { _, _ -> fake }
                rig.central.start()
                rig.scanner.sighting(computer())
                val node = adapter.accept().apply { soTimeout = 3000 }
                try {
                    val header = readAttachJson(node.getInputStream())
                    assertEquals(1, header.getInt("adapter"))
                    assertEquals("initiator", header.getString("role"))
                    assertEquals("ble", header.getString("kind"))
                    assertEquals(rig.host.table.snapshot().single().slot, header.getString("slot"))
                    assertTrue(header.getString("slot").startsWith("127.0.0.1:"))
                    assertFalse("dialled links never pin a peer", header.has("expected_peer"))
                    assertEquals(4, header.length())
                    assertEquals(listOf("fake-adapter.sock"), paths.toList())
                    assertEquals(1, rig.connector.opened.size)
                    assertEquals("AA:BB:CC:DD:EE:FF" to 0xa0, rig.connector.opened.single())
                    assertEquals(1, rig.host.budgets.used(dialled))
                    assertEquals(1, rig.central.status().dialled)
                    assertFalse(rig.central.status().dialling)
                } finally {
                    runCatching { node.close() }
                }
            } finally {
                rig.host.shutdown()
                runCatching { peer.close() }
                runCatching { radio.close() }
            }
        }
    }

    /** E-40, with the real table and bridges: the phone dials one neighbour under two addresses. */
    @Test fun aSecondLinkToTheSameNeighbourIsNotDialledAgainUntilTheFirstEnds() {
        ServerSocket(0, 8, InetAddress.getByName("127.0.0.1")).use { adapter ->
            adapter.soTimeout = 4000
            val sockets = CopyOnWriteArrayList<Socket>()
            val rig = Rig(connectLocal = adapterPipe(adapter))
            rig.connector.onOpen = { address, _ ->
                val (peer, radio) = loopbackPair()
                sockets.addAll(listOf(peer, radio))
                FakeRadioSocket(address, radio)
            }
            fun slotOf(node: Socket) = readAttachJson(node.getInputStream()).getString("slot")
            fun dialled() = rig.connector.opened.map { it.first }
            /** The node ends this link. The app asks about it and gets `alsoOn`. */
            fun end(node: Socket, slot: String, alsoOn: String?) {
                node.close()
                adapter.accept().use { question ->
                    assertEquals(slot, readAttachJson(question.getInputStream()).getString("ended"))
                    val body = JSONObject().put("also_on", alsoOn ?: JSONObject.NULL).toString().toByteArray()
                    DataOutputStream(question.getOutputStream()).apply { writeInt(body.size); write(body); flush() }
                }
            }
            fun awaitLinks(count: Int) {
                val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(3)
                while (rig.host.budgets.total() != count) {
                    check(System.nanoTime() < deadline) { "${rig.host.budgets.total()} links and not $count" }
                    Thread.sleep(5)
                }
            }
            try {
                rig.central.start()
                rig.scanner.sighting(computer("AA:AA:AA:AA:AA:01"))
                val first = adapter.accept()
                val firstSlot = slotOf(first)
                awaitLinks(1)
                rig.scheduler.advanceTo(20_000)
                rig.scanner.sighting(computer("AA:AA:AA:AA:AA:02"))
                val second = adapter.accept()
                val secondSlot = slotOf(second)
                awaitLinks(2)
                rig.scheduler.advanceTo(21_000)
                end(second, secondSlot, alsoOn = firstSlot)
                awaitLinks(1)
                assertEquals(0, rig.central.status().pausedAdvertisers)
                for (at in 30_000L..300_000L step 10_000) {
                    rig.scanner.sighting(computer("AA:AA:AA:AA:AA:02"))
                    rig.scheduler.advanceTo(at)
                }
                assertEquals(listOf("AA:AA:AA:AA:AA:01", "AA:AA:AA:AA:AA:02"), dialled())

                end(first, firstSlot, alsoOn = null)
                val third = adapter.accept()
                assertEquals("AA:AA:AA:AA:AA:02", dialled().last())
                third.close()
            } finally {
                rig.host.shutdown()
                sockets.forEach { runCatching { it.close() } }
            }
        }
    }

    @Test fun failedConnectReportsFailureAndPausesAdvertiser() {
        val (peer, radio) = loopbackPair()
        val rig = Rig()
        try {
            val fake = FakeRadioSocket("AA:BB:CC:DD:EE:FF", radio, onConnect = { _ -> throw IOException("no peer") })
            rig.connector.onOpen = { _, _ -> fake }
            rig.central.start()
            rig.scanner.sighting(computer())
            rig.scheduler.awaitDelay(BleDialPolicy.RETRY_GAP_MS)
            assertEquals(1, rig.connector.opened.size)
            assertTrue(rig.scheduler.delays.contains(BleDialPolicy.RETRY_GAP_MS))
            assertEquals(1, rig.central.status().pausedAdvertisers)
            assertTrue(fake.closed.get())
            assertTrue(rig.host.table.snapshot().isEmpty())
            assertEquals(0, rig.host.budgets.used(dialled))
            assertFalse(rig.central.status().dialling)
            assertEquals(0, rig.scheduler.pending(BleL2capDialer.DIAL_TIMEOUT_MS))
            assertEquals(1, rig.scheduler.maxPending(BleL2capDialer.DIAL_TIMEOUT_MS))
        } finally {
            rig.host.shutdown()
            runCatching { peer.close() }
            runCatching { radio.close() }
        }
    }

    @Test fun earlyClosedDialledLinkWaitsForRetryGap() {
        val (peer, radio) = loopbackPair()
        val rig = Rig()
        try {
            // connect() succeeds, then the bridge fails at connectLocal (no adapter socket) and
            // closes under 15 s: the policy must still apply the 1 s retry gap and not spin.
            val fake = FakeRadioSocket("AA:BB:CC:DD:EE:FF", radio)
            rig.connector.onOpen = { _, _ -> fake }
            rig.central.start()
            rig.scanner.sighting(computer())
            rig.scheduler.awaitDelay(BleDialPolicy.RETRY_GAP_MS)
            assertEquals(1, rig.connector.opened.size)
            assertTrue(rig.scheduler.delays.contains(BleDialPolicy.RETRY_GAP_MS))
            assertEquals(1, rig.central.status().pausedAdvertisers)
            assertTrue(rig.host.table.snapshot().isEmpty())
            assertEquals(0, rig.host.budgets.total())
            assertFalse(rig.central.status().dialling)
            assertEquals(0, rig.scheduler.pending(BleL2capDialer.DIAL_TIMEOUT_MS))
            assertEquals(1, rig.scheduler.maxPending(BleL2capDialer.DIAL_TIMEOUT_MS))
        } finally {
            rig.host.shutdown()
            runCatching { peer.close() }
            runCatching { radio.close() }
        }
    }

    @Test fun dialTimesOutAfterTwentySeconds() {
        val (peer, radio) = loopbackPair()
        val rig = Rig()
        val connecting = CountDownLatch(1)
        val closedLatch = CountDownLatch(1)
        val connectFinished = CountDownLatch(1)
        val socketClosed = AtomicBoolean(false)
        val socket = object : BleRadioSocket {
            override val address = "AA:BB:CC:DD:EE:FF"
            override val inputStream: InputStream get() = radio.getInputStream()
            override val outputStream: OutputStream get() = radio.getOutputStream()
            override fun connect() {
                connecting.countDown()
                try {
                    closedLatch.await(5, TimeUnit.SECONDS)
                    if (socketClosed.get()) throw IOException("closed")
                } finally {
                    connectFinished.countDown()
                }
            }
            override fun close() {
                socketClosed.set(true)
                closedLatch.countDown()
                runCatching { radio.close() }
            }
        }
        try {
            rig.connector.onOpen = { _, _ -> socket }
            rig.central.start()
            rig.scanner.sighting(computer())
            assertTrue("dial started", connecting.await(2, TimeUnit.SECONDS))
            assertEquals(20_000L, BleL2capDialer.DIAL_TIMEOUT_MS)
            assertTrue("timeout scheduled at 20 s: ${rig.scheduler.delays}", rig.scheduler.delays.contains(20_000L))
            rig.scheduler.advanceTo(20_000L)
            assertTrue(connectFinished.await(2, TimeUnit.SECONDS))
            assertEquals(1, rig.central.status().pausedAdvertisers)
            assertTrue(socketClosed.get())
            assertTrue(rig.host.table.snapshot().isEmpty())
            assertFalse(rig.central.status().dialling)
        } finally {
            rig.host.shutdown()
            runCatching { peer.close() }
            runCatching { radio.close() }
        }
    }

    @Test fun stopDuringDialCancelsTheDialAndStopsTheScan() {
        val (peer, radio) = loopbackPair()
        val attached = AtomicInteger(0)
        val rig = Rig(connectLocal = { _ ->
            attached.incrementAndGet()
            throw IOException("must not attach")
        })
        val connecting = CountDownLatch(1)
        val closedLatch = CountDownLatch(1)
        val socketClosed = AtomicBoolean(false)
        val socket = object : BleRadioSocket {
            override val address = "AA:BB:CC:DD:EE:FF"
            override val inputStream: InputStream get() = radio.getInputStream()
            override val outputStream: OutputStream get() = radio.getOutputStream()
            override fun connect() {
                connecting.countDown()
                closedLatch.await(5, TimeUnit.SECONDS)
                throw IOException("closed")
            }
            override fun close() {
                if (socketClosed.compareAndSet(false, true)) closedLatch.countDown()
                runCatching { radio.close() }
            }
        }
        try {
            rig.connector.onOpen = { _, _ -> socket }
            rig.central.start()
            rig.scanner.sighting(computer())
            assertTrue("dial started", connecting.await(2, TimeUnit.SECONDS))
            rig.central.stop()
            assertTrue("close during stop", closedLatch.await(2, TimeUnit.SECONDS))
            assertTrue(socketClosed.get())
            assertEquals("stop", rig.scanner.snapshot().last())
            val status = rig.central.status()
            assertFalse(status.running)
            assertFalse(status.scanning)
            assertFalse(status.dialling)
            assertNull(status.mode)
            assertTrue(rig.host.table.snapshot().isEmpty())
            assertEquals(0, rig.host.budgets.total())
            assertEquals(0, attached.get())
        } finally {
            rig.host.shutdown()
            runCatching { peer.close() }
            runCatching { radio.close() }
        }
    }

    @Test fun lateConnectSuccessAfterStopIsClosedAndNeverAttaches() {
        val (peer, radio) = loopbackPair()
        val attached = AtomicInteger(0)
        val rig = Rig(connectLocal = { _ ->
            attached.incrementAndGet()
            throw IOException("must not attach")
        })
        val connecting = CountDownLatch(1)
        val releaseConnect = CountDownLatch(1)
        val connectReturned = CountDownLatch(1)
        val postReturnClose = CountDownLatch(1)
        val closeCalls = AtomicInteger(0)
        val socketClosed = AtomicBoolean(false)
        val socket = object : BleRadioSocket {
            override val address = "AA:BB:CC:DD:EE:FF"
            override val inputStream: InputStream get() = radio.getInputStream()
            override val outputStream: OutputStream get() = radio.getOutputStream()
            override fun connect() {
                connecting.countDown()
                var interrupted = false
                val deadline = System.nanoTime() + 5_000_000_000L
                try {
                    while (true) {
                        val remaining = deadline - System.nanoTime()
                        if (remaining <= 0) throw IOException("timed out waiting to return success")
                        try {
                            if (releaseConnect.await(remaining, TimeUnit.NANOSECONDS)) break
                        } catch (_: InterruptedException) {
                            interrupted = true
                        }
                    }
                } finally {
                    if (interrupted) Thread.currentThread().interrupt()
                }
                connectReturned.countDown()
                // Deliberately returns success even though stop() cancelled the attempt.
            }
            override fun close() {
                socketClosed.set(true)
                if (closeCalls.incrementAndGet() >= 2) postReturnClose.countDown()
                runCatching { radio.close() }
            }
        }
        try {
            rig.connector.onOpen = { _, _ -> socket }
            rig.central.start()
            val savedScannerCallback = rig.scanner.onSighting
            rig.scanner.sighting(computer())
            assertTrue("dial started", connecting.await(2, TimeUnit.SECONDS))
            rig.central.stop()
            assertTrue("cancel closed the socket", socketClosed.get())
            releaseConnect.countDown()
            assertTrue("connect returned success after stop", connectReturned.await(2, TimeUnit.SECONDS))
            assertTrue("worker post-return close ran", postReturnClose.await(2, TimeUnit.SECONDS))
            assertTrue(socketClosed.get())
            assertEquals(0, attached.get())
            assertTrue(rig.host.table.snapshot().isEmpty())
            assertEquals(1, rig.connector.opened.size)
            // A scan callback captured before stop is ignored too.
            savedScannerCallback?.invoke(computer("BB:BB:CC:DD:EE:F0", 0xa1))
            assertFalse(rig.central.status().running)
            assertFalse(rig.central.status().dialling)
            assertEquals(1, rig.connector.opened.size)
        } finally {
            rig.host.shutdown()
            runCatching { peer.close() }
            runCatching { radio.close() }
        }
    }

    @Test fun staleConnectedFromAnOldGenerationIsClosedAndIgnored() {
        val fakeDialer = FakeDialer()
        val (peer, radio) = loopbackPair()
        val rig = Rig(dialerOverride = fakeDialer)
        try {
            val stale = FakeRadioSocket("stale", radio)
            rig.central.start()
            rig.scanner.sighting(computer())
            val oldCallback = checkNotNull(fakeDialer.lastCallback) { "dial callback captured" }
            assertEquals(1, fakeDialer.calls.size)
            rig.central.stop()
            assertEquals(1, fakeDialer.cancels.get())
            rig.central.start()
            oldCallback(BleDialResult.Connected(stale))
            assertTrue("stale Connected socket closed", stale.closed.get())
            assertTrue(rig.central.status().running)
            assertFalse(rig.central.status().dialling)
            assertTrue(rig.host.table.snapshot().isEmpty())
            assertEquals(0, rig.host.budgets.total())
            assertEquals(1, fakeDialer.calls.size)
        } finally {
            rig.host.shutdown()
            runCatching { peer.close() }
            runCatching { radio.close() }
        }
    }

    @Test fun scanFollowsThePlanAndStopsWhenDialSeatsAreFull() {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { adapter ->
            adapter.soTimeout = 4000
            val rig = Rig(connectLocal = adapterPipe(adapter))
            val pairs = List(2) { loopbackPair() }
            val sockets = pairs.mapIndexed { index, pair ->
                FakeRadioSocket(if (index == 0) "AA:BB:CC:DD:EE:FF" else "BB:BB:CC:DD:EE:FF", pair.second)
            }
            val nextSocket = AtomicInteger(0)
            val nodes = mutableListOf<Socket>()
            try {
                rig.connector.onOpen = { _, _ ->
                    val index = nextSocket.getAndIncrement()
                    check(index < sockets.size) { "unexpected dial" }
                    sockets[index]
                }
                rig.central.start()
                assertEquals(listOf("start BALANCED"), rig.scanner.snapshot())
                assertTrue(rig.central.status().scanning)
                assertEquals(BleScanMode.BALANCED, rig.central.status().mode)

                rig.scheduler.advanceTo(BleScanPlan.HUNT_MS)
                assertEquals(listOf("start BALANCED", "stop", "start LOW_POWER"), rig.scanner.snapshot())
                assertEquals(BleScanMode.LOW_POWER, rig.central.status().mode)
                assertTrue(rig.central.status().scanning)

                rig.scanner.sighting(computer("AA:BB:CC:DD:EE:FF", 0xa0))
                nodes.add(adapter.accept().apply { soTimeout = 0 })
                rig.central.status() // wait for the dial result to finish under the central lock
                assertEquals(1, rig.host.table.snapshot().size)

                rig.scanner.sighting(computer("BB:BB:CC:DD:EE:FF", 0xa1))
                nodes.add(adapter.accept().apply { soTimeout = 0 })
                rig.central.status()
                assertEquals(2, rig.host.table.snapshot().size)
                assertEquals("stop", rig.scanner.snapshot().last())
                assertFalse(rig.central.status().scanning)
                assertNull(rig.central.status().mode)

                rig.scheduler.advanceTo(200_000L)
                // Close one bridge from the fake adapter side: the real close callback releases the
                // seat and makes the current central restart the scan.
                runCatching { nodes.removeAt(0).close() }
                rig.scanner.awaitCalls("scan restart after link close") { calls ->
                    calls.lastOrNull()?.startsWith("start") == true && calls.count { it.startsWith("start") } == 3
                }
                assertTrue(rig.central.status().scanning)
                assertEquals(BleScanMode.BALANCED, rig.central.status().mode)
                assertEquals(1, rig.host.table.snapshot().size)
                assertEquals(1, rig.host.budgets.used(dialled))
            } finally {
                rig.host.shutdown()
                nodes.forEach { runCatching { it.close() } }
                pairs.forEach { (peer, radio) ->
                    runCatching { peer.close() }
                    runCatching { radio.close() }
                }
                sockets.forEach { runCatching { it.close() } }
            }
        }
    }

    @Test fun closeAllReleasesSeatsWhileABridgeCloseIsStillBlocked() {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { adapter ->
            adapter.soTimeout = 4000
            val closeStarted = CountDownLatch(1)
            val allowCloseFinish = CountDownLatch(1)
            val closerDone = CountDownLatch(1)
            var closerError: Throwable? = null
            val rig = Rig(connectLocal = adapterPipe(adapter))
            val pair = loopbackPair()
            val blockingSocket = FakeRadioSocket(
                "AA:BB:CC:DD:EE:FF", pair.second,
                onClose = { _ ->
                    closeStarted.countDown()
                    allowCloseFinish.await(5, TimeUnit.SECONDS)
                },
            )
            var node: Socket? = null
            try {
                rig.connector.onOpen = { _, _ -> blockingSocket }
                rig.central.start()
                rig.scanner.sighting(computer())
                node = adapter.accept().apply { soTimeout = 0 }
                rig.central.status()
                assertEquals(1, rig.host.table.snapshot().size)
                rig.central.stop()
                val closer = thread(isDaemon = true, name = "test-close-all") {
                    try {
                        rig.host.table.closeAll()
                    } catch (failure: Throwable) {
                        closerError = failure
                    } finally {
                        closerDone.countDown()
                    }
                }
                assertTrue("bridge close started", closeStarted.await(2, TimeUnit.SECONDS))
                // The first close is blocked before its closed callback. A second closeAll must
                // still take the single ownership transition so the seat is free on return.
                rig.host.table.closeAll()
                assertTrue(rig.host.table.snapshot().isEmpty())
                assertEquals(0, rig.host.budgets.total())
                allowCloseFinish.countDown()
                assertTrue("closer finished", closerDone.await(2, TimeUnit.SECONDS))
                closer.join(1000)
                assertNull(closerError)
                assertEquals(0, rig.host.budgets.total())
                assertTrue(rig.host.table.snapshot().isEmpty())
                assertEquals(1, blockingSocket.closeCalls.get())
            } finally {
                allowCloseFinish.countDown()
                runCatching { node?.close() }
                rig.host.shutdown()
                runCatching { pair.first.close() }
                runCatching { pair.second.close() }
                runCatching { blockingSocket.close() }
            }
        }
    }

    @Test fun quickRestartNotifiesCurrentCentralWhenAnOldLinkReleases() {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { adapter ->
            adapter.soTimeout = 4000
            val rig = Rig(connectLocal = adapterPipe(adapter))
            val pairs = List(2) { loopbackPair() }
            val sockets = pairs.mapIndexed { index, pair ->
                FakeRadioSocket(if (index == 0) "AA:BB:CC:DD:EE:FF" else "BB:BB:CC:DD:EE:FF", pair.second)
            }
            val nextSocket = AtomicInteger(0)
            val nodes = mutableListOf<Socket>()
            try {
                rig.connector.onOpen = { _, _ -> sockets[nextSocket.getAndIncrement()] }
                val old = rig.central
                old.start()
                rig.scanner.sighting(computer("AA:BB:CC:DD:EE:FF", 0xa0))
                nodes.add(adapter.accept().apply { soTimeout = 0 })
                old.status()
                rig.scanner.sighting(computer("BB:BB:CC:DD:EE:FF", 0xa1))
                nodes.add(adapter.accept().apply { soTimeout = 0 })
                old.status()
                assertEquals(2, rig.host.table.snapshot().size)
                assertFalse(old.status().scanning)

                old.stop()
                val newScanner = FakeScanner()
                val replacement = rig.restartCentral(scanner = newScanner)
                replacement.start()
                // Both old dial seats are still held, so the new central has no scan wake yet.
                assertTrue("new central has not scanned", newScanner.snapshot().isEmpty())
                assertFalse(replacement.status().scanning)

                runCatching { nodes.removeAt(0).close() }
                newScanner.awaitCalls("current central restarts scanning") { calls ->
                    calls.any { it.startsWith("start") }
                }
                assertTrue(replacement.status().scanning)
                assertEquals(BleScanMode.BALANCED, replacement.status().mode)
                assertEquals(1, rig.host.table.snapshot().size)
                assertEquals(1, rig.host.budgets.used(dialled))
            } finally {
                rig.host.shutdown()
                nodes.forEach { runCatching { it.close() } }
                pairs.forEach { (peer, radio) ->
                    runCatching { peer.close() }
                    runCatching { radio.close() }
                }
                sockets.forEach { runCatching { it.close() } }
            }
        }
    }

    @Test fun refusedAcceptedLinkLeavesTheDialPolicyUnchanged() {
        ServerSocket(0, 4, InetAddress.getByName("127.0.0.1")).use { adapter ->
            val rig = Rig(connectLocal = adapterPipe(adapter))
            val pairs = List(3) { loopbackPair() }
            val sockets = pairs.mapIndexed { index, pair ->
                FakeRadioSocket("0$index", pair.second)
            }
            val mode = BleLinkMode.Protected("fake-adapter.sock", null)
            try {
                rig.central.start()
                assertTrue(rig.host.attachAccepted(sockets[0], mode) is BleLinkTable.AttachResult.Opened)
                assertTrue(rig.host.attachAccepted(sockets[1], mode) is BleLinkTable.AttachResult.Opened)
                assertEquals(2, rig.central.trackedAcceptedLinks())
                val refused = rig.host.attachAccepted(sockets[2], mode)
                assertTrue(refused is BleLinkTable.AttachResult.Refused)
                assertTrue(sockets[2].closed.get())
                assertEquals("a refused accept must not call linkAccepted", 2, rig.central.trackedAcceptedLinks())
                assertEquals(2, rig.host.budgets.used(accepted))
                assertEquals(0, rig.host.budgets.used(dialled))
            } finally {
                rig.host.shutdown()
                pairs.forEach { (peer, radio) ->
                    runCatching { peer.close() }
                    runCatching { radio.close() }
                }
                sockets.forEach { runCatching { it.close() } }
            }
        }
    }

    @Test fun bluetoothTurnedOffStopsScanAndDial() {
        val (peer, radio) = loopbackPair()
        val rig = Rig()
        val connecting = CountDownLatch(1)
        val closedLatch = CountDownLatch(1)
        val socketClosed = AtomicBoolean(false)
        val socket = object : BleRadioSocket {
            override val address = "AA:BB:CC:DD:EE:FF"
            override val inputStream: InputStream get() = radio.getInputStream()
            override val outputStream: OutputStream get() = radio.getOutputStream()
            override fun connect() {
                connecting.countDown()
                closedLatch.await(5, TimeUnit.SECONDS)
                throw IOException("closed")
            }
            override fun close() {
                if (socketClosed.compareAndSet(false, true)) closedLatch.countDown()
                runCatching { radio.close() }
            }
        }
        try {
            rig.connector.onOpen = { _, _ -> socket }
            rig.central.start()
            rig.scanner.sighting(computer())
            assertTrue("dial started", connecting.await(2, TimeUnit.SECONDS))
            // BleTransport's Bluetooth-off receiver calls fail() -> stop(); its pure part is
            // BleLinkHost.shutdown(), which stops the central and closes every link.
            rig.host.shutdown()
            assertTrue("dial socket closed", closedLatch.await(2, TimeUnit.SECONDS))
            assertTrue(socketClosed.get())
            assertNull(rig.host.currentCentral())
            assertEquals("stop", rig.scanner.snapshot().last())
            val status = rig.central.status()
            assertFalse(status.running)
            assertFalse(status.scanning)
            assertFalse(status.dialling)
            assertNull(status.mode)
            assertEquals(0, status.pausedAdvertisers)
            assertTrue(rig.host.table.snapshot().isEmpty())
            assertEquals(0, rig.host.budgets.total())
        } finally {
            rig.host.shutdown()
            runCatching { peer.close() }
            runCatching { radio.close() }
        }
    }

    @Test fun fourQuickStartStopCyclesStayUnderThreeScanStartsInThirtySeconds() {
        val rig = Rig()
        try {
            repeat(4) {
                val central = rig.restartCentral()
                central.start()
                central.stop()
            }
            val calls = rig.scanner.snapshot()
            assertEquals(3, calls.count { it.startsWith("start") })
            assertEquals(3, calls.count { it == "stop" })
            val next = rig.restartCentral()
            next.start()
            assertFalse("limit holds the scan until 30 s have passed", next.status().scanning)
            rig.scheduler.advanceTo(BleScanPlan.START_WINDOW_MS)
            val after = rig.scanner.awaitCalls("scan resumes after the window") { list ->
                list.count { it.startsWith("start") } == 4
            }
            assertEquals(4, after.count { it.startsWith("start") })
            assertTrue(next.status().scanning)
            assertEquals(BleScanMode.BALANCED, next.status().mode)
        } finally {
            rig.host.shutdown()
        }
    }
}
