package org.estudely.pathweft

import android.app.ActivityManager
import android.app.ApplicationExitInfo
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class TestingTelemetryTest {
    private val validKey = "0123456789abcdef0123456789abcdef"

    @Before fun setUp() {
        TestingTelemetry.resetForTest()
        TestingTelemetry.requiredForTest = null
        DeliveryCheckKey.appKeyForTest = validKey
    }

    @After fun tearDown() {
        TestingTelemetry.resetForTest()
        TestingTelemetry.requiredForTest = null
        DeliveryCheckKey.appKeyForTest = null
    }

    @Test fun requiredDependsOnOverrideAndValidKey() {
        assertTrue(TestingTelemetry.required)
        TestingTelemetry.requiredForTest = false
        assertFalse(TestingTelemetry.required)
        TestingTelemetry.requiredForTest = true
        assertTrue(TestingTelemetry.required)
        DeliveryCheckKey.appKeyForTest = ""
        assertFalse(TestingTelemetry.required)
    }

    @Test fun scrubCrashNeverIncludesMessageOrCauseMessageAndFiltersFrames() {
        val secret = "SUPER_SECRET_USER_MESSAGE_12345"
        val cause = IllegalArgumentException("CAUSE_SECRET_99999").apply {
            stackTrace = arrayOf(
                StackTraceElement("com.thirdparty.Sdk", "leak", "Sdk.java", 10),
                StackTraceElement("kotlin.Preconditions", "require", "Preconditions.kt", 42),
            )
        }
        val err = IllegalStateException(secret, cause).apply {
            val frames = mutableListOf<StackTraceElement>()
            frames.add(StackTraceElement("com.example.Noise", "skip", "Noise.java", 1))
            repeat(12) { i ->
                frames.add(StackTraceElement("org.estudely.pathweft.MainActivity", "step$i", "MainActivity.kt", i + 10))
            }
            stackTrace = frames.toTypedArray()
        }

        val json = TestingTelemetry.scrubCrash(err, atMs = 1_766_650_000_000L)
        val raw = json.toString()

        assertFalse("must never contain message", raw.contains(secret))
        assertFalse("must never contain cause message", raw.contains("CAUSE_SECRET_99999"))
        assertFalse("must never emit message key", json.has("message"))
        assertEquals(
            setOf("at_ms", "kind", "name", "where", "frames"),
            json.keys().asSequence().toSet(),
        )
        assertEquals("kotlin_crash", json.getString("kind"))
        assertEquals("java.lang.IllegalStateException", json.getString("name"))
        val frames = json.getJSONArray("frames")
        assertEquals(TestingTelemetry.MAX_CRASH_FRAMES, frames.length())
        for (i in 0 until frames.length()) {
            val f = frames.getString(i)
            assertTrue("unexpected frame: $f", f.startsWith("org.estudely.pathweft."))
            assertTrue("frame too long", f.length <= TestingTelemetry.MAX_CRASH_FRAME_LEN)
        }
        assertTrue(json.getString("where").startsWith("org.estudely.pathweft.MainActivity.step0:10"))
    }

    @Test fun sanitizersClampAndStripUnsafeCharacters() {
        assertEquals("abc_def", TestingTelemetry.sanitizeKey("abc def"))
        assertEquals(TestingTelemetry.MAX_KEY_LEN, TestingTelemetry.sanitizeKey("a".repeat(80)).length)
        assertEquals("ok_key:1-2.3", TestingTelemetry.sanitizeKey("ok_key:1-2.3"))
        assertEquals("hello_world", TestingTelemetry.sanitizeAscii("hello\nworld", 40))
        assertEquals(40, TestingTelemetry.sanitizeAscii("x".repeat(100), 40).length)
    }

    /** Review F5: after an accepted report the peak is the links open now, never lost. */
    @Test fun peaksResetToWhatIsOpenNowAndKeepPeaksAfterTheSnapshot() {
        val counters = TestingTelemetry.RadioCounters()
        counters.recordBleDialled(openLinks = 4)
        counters.recordLanPeers(3)
        val first = counters.snapshot()
        assertEquals(4, first.blePeakLinks)
        assertEquals(3, first.lanPeers)
        counters.commit(first)
        val cleared = counters.snapshot()
        assertEquals("reset to the links open now, not to zero", 4, cleared.blePeakLinks)
        assertEquals(3, cleared.lanPeers)

        // A higher peak after the snapshot is not lost: it stays until its own report.
        val second = counters.snapshot()
        counters.recordBleDialled(openLinks = 6)
        counters.recordBleDialled(openLinks = 5)
        counters.commit(second)
        assertEquals("the after-snapshot peak survives", 6, counters.snapshot().blePeakLinks)

        // E-106: a post-snapshot peak lower than the committed peak is still preserved for the next
        // report even if open links fall further before commit, and falls back to open-now once committed.
        counters.recordBleOpenNow(1)
        val third = counters.snapshot()
        assertEquals(6, third.blePeakLinks)
        counters.recordBleAccepted(openLinks = 3)
        counters.recordBleOpenNow(1)
        counters.commit(third)
        assertEquals("post-snapshot peak lower than sent peak is kept", 3, counters.snapshot().blePeakLinks)

        val fourth = counters.snapshot()
        counters.recordBleOpenNow(0)
        counters.commit(fourth)
        assertEquals("peak resets to 0 once all links close", 0, counters.snapshot().blePeakLinks)
    }

    @Test fun radioCountersCommitOnlyOnSuccessAndKeepPeaksAndCapMaps() {
        val counters = TestingTelemetry.RadioCounters()
        counters.recordBleAccepted(openLinks = 2)
        counters.recordBleDialled(openLinks = 4)
        counters.recordBleDialFail("gatt 133!")
        counters.recordBleShortDrop()
        counters.recordLanPeers(3)
        counters.recordLanPeers(1)
        counters.recordAwareOk()
        counters.recordAwareFail("aware_timeout")
        counters.recordP2pOk()
        counters.recordP2pFail("p2p_busy")
        counters.recordRelayConnect()
        counters.recordRelayDisconnect()
        counters.recordRelay429()
        counters.recordRelayPubFail()
        counters.recordRelayQualify("ok")

        repeat(25) { i -> counters.recordBleError("err_$i") }
        val snap = counters.snapshot()
        assertEquals(TestingTelemetry.MAX_MAP_KEYS, snap.bleErrors.size)
        assertEquals(4, snap.blePeakLinks)
        assertEquals(3, snap.lanPeers)

        val json = snap.toJson()
        val expectedKeys = setOf(
            "ble_accepted", "ble_dialled", "ble_dial_fail", "ble_short_drop",
            "ble_peak_links", "ble_errors", "lan_peers", "aware_ok", "aware_fail",
            "p2p_ok", "p2p_fail", "wifi_errors", "relay_connects",
            "relay_disconnects", "relay_429", "relay_pub_fail", "relay_qualify",
        )
        assertEquals(expectedKeys, json.keys().asSequence().toSet())

        // Simulate concurrent increment after snapshot, before commit.
        counters.recordBleAccepted(openLinks = 5)
        counters.commit(snap)

        val after = counters.snapshot()
        assertEquals(1, after.bleAccepted)
        assertEquals(0, after.bleDialled)
        assertEquals(0, after.bleDialFail)
        assertEquals(0, after.bleShortDrop)
        assertEquals(5, after.blePeakLinks) // Arrived after the snapshot: kept for the next report.
        assertEquals(1, after.lanPeers) // Nothing higher arrived: reset to the peers open now.
        assertTrue(after.bleErrors.isEmpty())
    }

    @Test fun problemMarksAllowOnlyFiveTagsAndEnforce15sCooldown() {
        var clock = 100_000L
        val marks = TestingTelemetry.ProblemMarks { clock }

        assertNull("free text rejected", marks.tryMark("arbitrary text"))
        assertNull("unknown tag rejected", marks.tryMark("other"))

        val first = marks.tryMark("message_stuck")
        assertNotNull(first)
        assertEquals("message_stuck", first!!.getString("tag"))
        assertEquals(setOf("at_ms", "tag"), first.keys().asSequence().toSet())

        clock += 14_999L
        assertNull("within cooldown", marks.tryMark("bluetooth_dropped"))

        clock += 1L
        val second = marks.tryMark("bluetooth_dropped")
        assertNotNull(second)
        assertEquals("bluetooth_dropped", second!!.getString("tag"))

        assertEquals(5, TestingTelemetry.ALLOWED_MARK_TAGS.size)
        for (tag in TestingTelemetry.ALLOWED_MARK_TAGS) {
            clock += TestingTelemetry.MARK_COOLDOWN_MS
            assertNotNull("tag $tag should work", marks.tryMark(tag))
        }
    }

    @Test fun exitAndStorageAndStandbyMappingsStayWithinAllowlists() {
        assertEquals("lt500mb", TestingTelemetry.freeStorageBucket(100L))
        assertEquals("lt2gb", TestingTelemetry.freeStorageBucket(1_000L * 1024L * 1024L))
        assertEquals("ok", TestingTelemetry.freeStorageBucket(3_000L * 1024L * 1024L))
        assertEquals("unknown", TestingTelemetry.freeStorageBucket(-1L))

        assertEquals("active", TestingTelemetry.standbyBucketName(10))
        assertEquals("working_set", TestingTelemetry.standbyBucketName(20))
        assertEquals("frequent", TestingTelemetry.standbyBucketName(30))
        assertEquals("rare", TestingTelemetry.standbyBucketName(40))
        assertEquals("restricted", TestingTelemetry.standbyBucketName(45))
        assertEquals("exempt", TestingTelemetry.standbyBucketName(5))
        assertEquals("unknown", TestingTelemetry.standbyBucketName(999))

        assertEquals("allowed", TestingTelemetry.keepRunningName(KeepRunningState.ALLOWED))
        assertEquals("may_pause", TestingTelemetry.keepRunningName(KeepRunningState.MAY_PAUSE))
        assertEquals("background_restricted", TestingTelemetry.keepRunningName(KeepRunningState.BACKGROUND_RESTRICTED))
        assertEquals("unknown", TestingTelemetry.keepRunningName(KeepRunningState.UNKNOWN))

        val reasons = listOf(
            ApplicationExitInfo.REASON_ANR,
            ApplicationExitInfo.REASON_CRASH,
            ApplicationExitInfo.REASON_CRASH_NATIVE,
            ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE,
            ApplicationExitInfo.REASON_FREEZER,
            ApplicationExitInfo.REASON_INITIALIZATION_FAILURE,
            ApplicationExitInfo.REASON_LOW_MEMORY,
            ApplicationExitInfo.REASON_OTHER,
            ApplicationExitInfo.REASON_PERMISSION_CHANGE,
            ApplicationExitInfo.REASON_EXIT_SELF,
            ApplicationExitInfo.REASON_SIGNALED,
            ApplicationExitInfo.REASON_USER_REQUESTED,
            ApplicationExitInfo.REASON_USER_STOPPED,
            9999,
        )
        for (r in reasons) {
            assertTrue(TestingTelemetry.mapExitReason(r) in TestingTelemetry.ALLOWED_EXIT_REASONS)
        }

        val importances = listOf(
            ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND,
            ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND_SERVICE,
            ActivityManager.RunningAppProcessInfo.IMPORTANCE_VISIBLE,
            ActivityManager.RunningAppProcessInfo.IMPORTANCE_PERCEPTIBLE,
            ActivityManager.RunningAppProcessInfo.IMPORTANCE_CACHED,
            ActivityManager.RunningAppProcessInfo.IMPORTANCE_GONE,
            9999,
        )
        for (imp in importances) {
            assertTrue(TestingTelemetry.mapExitImportance(imp) in TestingTelemetry.ALLOWED_EXIT_IMPORTANCES)
        }
    }

    @Test
    fun classifiersStripMacsAndPaths() {
        assertEquals("timeout", TestingTelemetry.classifyBleDialError("Timed out after 10000 ms"))
        // Review F1: Android's ordinary quick failure mentions "timeout"; it is not our timer.
        assertEquals(
            "read_failed",
            TestingTelemetry.classifyBleDialError("read failed, socket might closed or timeout, read ret: -1"),
        )
        assertEquals("dial_failed", TestingTelemetry.classifyBleDialError("socket timeout"))
        assertEquals("gatt_133", TestingTelemetry.classifyBleDialError("GATT status 133 AA:BB:CC:DD:EE:FF"))
        assertEquals("attach_refused", TestingTelemetry.classifyBleDialError("attach_refused"))
        assertEquals("dial_failed", TestingTelemetry.classifyBleDialError("connect failed to Pixel AA:BB:CC:DD:EE:FF"))
        assertEquals("already_running", TestingTelemetry.classifyStartError("node already running"))
        assertEquals("invalid_settings", TestingTelemetry.classifyStartError("invalid node settings: /data/user/0/secret"))
        assertEquals("start_failed", TestingTelemetry.classifyStartError("weird /home/alice/key.txt error"))
    }
}
