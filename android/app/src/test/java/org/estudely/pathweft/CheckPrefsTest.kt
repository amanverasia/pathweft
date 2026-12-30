package org.estudely.pathweft

import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.nio.file.Files
import java.util.TimeZone
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * E-116: Settings rows stay visible while Pathweft is off, starting, or on; switches changed while
 * off are saved without starting the network or touching keys, survive an app restart, and hold
 * after Pathweft starts; actions needing the network say so instead of vanishing.
 */
class CheckPrefsTest {
    private val validAppKey = "0123456789abcdef0123456789abcdef"
    private val now = 1_798_309_200_000L
    private val utc = TimeZone.getTimeZone("UTC")
    private lateinit var store: MemoryCheckPrefsStore

    @Before fun setUp() {
        store = MemoryCheckPrefsStore()
        CheckPrefs.storeForTest = store
        CheckPrefs.agreedForTest = true
        DeliveryCheckKey.appKeyForTest = validAppKey
        DirectTrial.shownForTest = true
        DirectTrial.apiForTest = 31
        TestingTelemetry.requiredForTest = true
    }

    @After fun tearDown() {
        CheckPrefs.storeForTest = null
        CheckPrefs.agreedForTest = null
        DeliveryCheckKey.appKeyForTest = null
        DeliveryCheck.bridgeForTest = null
        DirectCheck.bridgeForTest = null
        DirectTrial.shownForTest = null
        DirectTrial.apiForTest = null
        TestingTelemetry.requiredForTest = null
    }

    private fun buildSettings(
        running: Boolean,
        liveDelivery: DeliveryCheckStatus,
        liveDirect: DirectStatus,
    ): SettingsScreen {
        val (delivery, direct) = SettingsModel.resolveCheckStatuses(
            running = running,
            liveDelivery = liveDelivery,
            liveDirect = liveDirect,
            appKey = validAppKey,
        )
        return SettingsModel.build(
            SettingsInput(
                running = running,
                blocked = 0,
                version = "0.3.25",
                internetText = if (running) "On · 3 relays" else "Pathweft is off.",
                internetOn = true,
                deliveryCheck = delivery,
                deliveryCheckTexts = DeliveryCheckXmlTexts,
                deliveryCheckNowMs = now,
                deliveryCheckTimeZone = utc,
                directCheck = direct,
                directCheckTexts = DirectXmlTexts,
                keepRunning = KeepRunningState.ALLOWED,
            ),
            SettingsXmlTexts,
        )
    }

    private fun titles(screen: SettingsScreen): List<String> = screen.items.mapNotNull {
        when (it) {
            is SettingsItem.Toggle -> it.title
            is SettingsItem.KeepRunning -> it.title
            is SettingsItem.DirectToggle -> it.title
            is SettingsItem.InternetToggle -> it.title
            is SettingsItem.Link -> it.title
            else -> null
        }
    }

    @Test fun allSettingsRowsShowWhenOffStartingAndOn() {
        // Off: neither live status exists, yet every row is present.
        val off = buildSettings(running = false, DeliveryCheckStatus.UNAVAILABLE, DirectStatus.UNAVAILABLE)
        // Starting: network flag is true, live status replies have not arrived yet.
        val starting = buildSettings(running = true, DeliveryCheckStatus.UNAVAILABLE, DirectStatus.UNAVAILABLE)
        // On: live statuses arrived.
        val on = buildSettings(
            running = true,
            DeliveryCheckStatus(available = true, on = true, testerDisplay = "7F3K-92QD"),
            DirectStatus(available = true, on = true, state = "ready"),
        )

        val expectedTitles = listOf(
            "Start by itself",
            "Show names in notifications",
            "Keep Pathweft running",
            "Testing data (required)",
            "Test direct connections",
            "Internet",
            "Blocked people",
            "Nearby",
            "Developer & advanced",
            "Show the guide",
            "Report a person or a problem",
            "Terms of use",
            "Privacy policy",
            "Open-source licences",
        )
        assertEquals(expectedTitles, titles(off))
        assertEquals(expectedTitles, titles(starting))
        assertEquals(expectedTitles, titles(on))

        // Direct row says why while off; the required testing-data link keeps its place too.
        val directOff = off.items.filterIsInstance<SettingsItem.DirectToggle>().single()
        assertTrue(directOff.on)
        assertEquals("On. Turn Pathweft on first.", directOff.text)
        assertEquals("Developer & advanced", off.items.filterIsInstance<SettingsItem.Link>().single { it.target == SettingsTarget.RAW }.title)
    }

    @Test fun directSwitchChangedWhileOffHoldsAcrossRestartAndStart() {
        var running = false
        var nodeDirectOn = true
        var userChoseOff = false
        val calls = mutableListOf<String>()
        val directBridge = object : DirectBridge {
            override fun isRunning() = running
            override fun status(): JSONObject {
                calls += "status"
                return JSONObject().put("ok", true).put(
                    "result",
                    JSONObject().put("available", true).put("on", nodeDirectOn).put("state", if (nodeDirectOn) "ready" else "off"),
                )
            }
            override fun set(on: Boolean): JSONObject {
                calls += "set:$on"
                nodeDirectOn = on
                if (!on) userChoseOff = true
                return status()
            }
            override fun testNow() = JSONObject().put("ok", false)
            override fun defaultOn(): JSONObject {
                calls += "defaultOn"
                if (!userChoseOff) nodeDirectOn = true
                return status()
            }
        }
        val deliveryBridge = object : DeliveryCheckBridge {
            override fun isRunning() = running
            override fun checkStatus() = JSONObject().put("ok", true).put(
                "result", JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD"),
            )
            override fun checkSet(payload: JSONObject) = checkStatus()
            override fun checkNextUpload() = JSONObject().put("ok", true).put("result", JSONObject().put("action", "none"))
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
            override fun internetStatus() = JSONObject().put("ok", true)
        }
        DirectCheck.bridgeForTest = directBridge
        DeliveryCheck.bridgeForTest = deliveryBridge

        // 1. Pathweft is OFF: turn "Test direct connections" off. Zero bridge calls happen.
        val done = CountDownLatch(1)
        var afterToggle: DirectStatus? = null
        DirectCheck.set(false) {
            afterToggle = it
            done.countDown()
        }
        assertTrue(done.await(5, TimeUnit.SECONDS))
        assertFalse(afterToggle!!.on)
        assertTrue("must not touch native bridge while off", calls.isEmpty())
        assertTrue(CheckPrefs.isDirectPending())

        // 2. Simulated app restart while Pathweft is still OFF: reading status sees OFF, zero bridge calls.
        val afterRestartOff = DirectCheck.statusNow()
        assertFalse(afterRestartOff.on)
        assertTrue(calls.isEmpty())
        val screenOff = buildSettings(running = false, DeliveryCheckStatus.UNAVAILABLE, DirectStatus.UNAVAILABLE)
        assertFalse(screenOff.items.filterIsInstance<SettingsItem.DirectToggle>().single().on)

        // 3. Pathweft starts: applyPending runs BEFORE defaultOn, so node saves OFF and defaultOn keeps it OFF.
        running = true
        CheckPrefs.applyPending(deliveryBridge, directBridge)
        DirectCheck.defaultOn()
        assertFalse(CheckPrefs.isDirectPending())
        assertFalse("node must honour offline switch-off", nodeDirectOn)
        assertTrue("user_chose_off recorded before defaultOn", userChoseOff)
        assertEquals(listOf("set:false", "status", "defaultOn", "status"), calls)

        // 4. Live read and subsequent app restart while off both hold OFF.
        assertFalse(DirectCheck.statusNow().on)
        running = false
        assertFalse(DirectCheck.statusNow().on)
    }

    @Test fun requiredTestingDataIsOnWhileOffToday() {
        // Today TestingTelemetry.required is true: an old saved "off" never hides testing data.
        CheckPrefs.saveDeliveryChoice(on = false, deleteResults = false)
        val status = CheckPrefs.deliveryOfflineStatus(validAppKey)
        assertTrue(status.available)
        assertTrue(status.on)
        val items = DeliveryCheck.settingsItems(status, DeliveryCheckXmlTexts)
        assertEquals(1, items.size)
        val link = items.single() as SettingsItem.Link
        assertEquals(SettingsTarget.DELIVERY_CHECK_SENT, link.target)
        assertEquals("Testing data (required)", link.title)
    }

    @Test fun oldSavedOnDeliveryIsNotHonouredWhenTestingTelemetryIsNotRequired() {
        // E-120 pre-public-beta safeguard (D-136 / Opus 5.6): once the toggle UI is gone, flipping
        // TestingTelemetry.required off must not let a previously saved "on" preference stay in force.
        TestingTelemetry.requiredForTest = false
        // A saved "on" from the old toggle, already applied (no pending write).
        CheckPrefs.saveDeliveryChoice(on = true, deleteResults = false)
        CheckPrefs.clearDeliveryPending(DeliveryCheckStatus(available = true, on = true))
        assertEquals(true, store.getBoolean("delivery_on"))
        assertEquals(DeliveryCheckStatus.UNAVAILABLE, CheckPrefs.deliveryOfflineStatus(validAppKey))
        assertEquals(emptyList<SettingsItem>(), DeliveryCheck.settingsItems(CheckPrefs.deliveryOfflineStatus(validAppKey), DeliveryCheckXmlTexts))

        // A stale pending "on" from the old toggle is dropped, never sent to the node.
        CheckPrefs.saveDeliveryChoice(on = true, deleteResults = false)
        val calls = mutableListOf<String>()
        val deliveryBridge = object : DeliveryCheckBridge {
            override fun isRunning() = true
            override fun checkStatus() = JSONObject().put("ok", true).put(
                "result", JSONObject().put("available", true).put("on", false),
            )
            override fun checkSet(payload: JSONObject): JSONObject {
                calls += "set:" + payload.optBoolean("on", false)
                return checkStatus()
            }
            override fun checkNextUpload() = JSONObject().put("ok", true).put("result", JSONObject().put("action", "none"))
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
            override fun internetStatus() = JSONObject().put("ok", true)
        }
        val directBridge = object : DirectBridge {
            override fun isRunning() = true
            override fun status() = JSONObject().put("ok", true).put("result", JSONObject().put("available", true).put("on", false).put("state", "off"))
            override fun set(on: Boolean) = status()
            override fun testNow() = JSONObject().put("ok", false)
        }
        CheckPrefs.applyPending(deliveryBridge, directBridge)
        assertFalse(CheckPrefs.isDeliveryPending())
        assertEquals(false, store.getBoolean("delivery_on"))
        assertTrue(calls.none { it == "set:true" })
        assertFalse(CheckPrefs.deliveryOfflineStatus(validAppKey).available)
    }

    @Test fun deleteWhileOffIsAppliedAtNextStartInRequiredAndOptionalModes() {
        for (required in listOf(true, false)) {
            TestingTelemetry.requiredForTest = required
            store = MemoryCheckPrefsStore()
            CheckPrefs.storeForTest = store
            var running = false
            var nodeOn = true
            var deletePending = false
            val calls = mutableListOf<String>()
            val deliveryBridge = object : DeliveryCheckBridge {
                override fun isRunning() = running
                override fun checkStatus() = JSONObject().put("ok", true).put(
                    "result", JSONObject().put("available", true).put("on", nodeOn).put("delete_pending", deletePending),
                )
                override fun checkSet(payload: JSONObject): JSONObject {
                    val on = payload.optBoolean("on", false)
                    val del = payload.optBoolean("delete_results", false)
                    calls += "set:on=$on:del=$del"
                    nodeOn = on
                    if (del) deletePending = true
                    return checkStatus()
                }
                override fun checkNextUpload() = JSONObject().put("ok", true).put("result", JSONObject().put("action", "none"))
                override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
                override fun internetStatus() = JSONObject().put("ok", true)
            }
            val directBridge = object : DirectBridge {
                override fun isRunning() = true
                override fun status() = JSONObject().put("ok", true).put("result", JSONObject().put("available", true).put("on", false).put("state", "off"))
                override fun set(on: Boolean) = status()
                override fun testNow() = JSONObject().put("ok", false)
            }
            val executor = java.util.concurrent.Executors.newSingleThreadScheduledExecutor()
            try {
                val worker = DeliveryCheckWorker(
                    bridgeProvider = { deliveryBridge },
                    appKeyProvider = { validAppKey },
                    executor = executor,
                )
                val offlineDone = CountDownLatch(1)
                worker.switchOff(
                    DeliveryCheck.buildSetPayload(on = false, deleteResults = true),
                    deleteResults = true,
                    afterDelete = true,
                ) { offlineDone.countDown() }
                assertTrue("offline switchOff callback", offlineDone.await(5, TimeUnit.SECONDS))
                assertTrue("no bridge call while off", calls.isEmpty())
                assertTrue("pending delete saved while off", CheckPrefs.isDeliveryPending())
                assertEquals(true, store.getBoolean("delivery_delete"))
                assertEquals(false, store.getBoolean("delivery_on"))
                if (!required) assertFalse("off while off", CheckPrefs.deliveryOfflineStatus(validAppKey).on)

                running = true
                var deleteQueued = false
                CheckPrefs.applyPending(deliveryBridge, directBridge) { deleteQueued = true }
                assertEquals(listOf("set:on=false:del=true"), calls)
                assertTrue("delete upload queued", deleteQueued)
                assertFalse(CheckPrefs.isDeliveryPending())
                assertEquals(false, store.getBoolean("delivery_delete"))
                assertEquals(false, store.getBoolean("delivery_on"))
            } finally {
                executor.shutdownNow()
            }
        }
    }

    @Test fun actionsNeedingNetworkSayTurnPathweftOnFirstWhileOff() {
        val offlineDirect = CheckPrefs.directOfflineStatus(deliveryOn = true)
        assertTrue(offlineDirect.on)
        val page = DirectModel.page(offlineDirect, { it }, now, utc, DirectXmlTexts, testing = false)
        assertEquals("On. Turn Pathweft on first.", page.feedback)
        assertFalse("Test now button disabled while Pathweft is off", page.buttonEnabled)

        val stoppedDelivery = object : DeliveryCheckBridge {
            override fun isRunning() = false
            override fun checkStatus() = error("must not call while stopped")
            override fun checkSet(payload: JSONObject) = error("must not call while stopped")
            override fun checkNextUpload() = error("must not call while stopped")
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = error("must not call while stopped")
            override fun internetStatus() = error("must not call while stopped")
        }
        DeliveryCheck.bridgeForTest = stoppedDelivery

        val testLatch = CountDownLatch(1)
        var testReply: DeliveryCheckTestNowReply? = null
        DeliveryCheck.testNow {
            testReply = it
            testLatch.countDown()
        }
        assertTrue(testLatch.await(5, TimeUnit.SECONDS))
        assertEquals(TestNowErrorKind.NOT_ON, testReply!!.errorKind)

        val worker = DeliveryCheckWorker(bridgeProvider = { stoppedDelivery }, appKeyProvider = { validAppKey })
        val sendLatch = CountDownLatch(1)
        var sendOutcome: DeliveryCheckSendNowOutcome? = null
        worker.sendNow {
            sendOutcome = it
            sendLatch.countDown()
        }
        assertTrue(sendLatch.await(5, TimeUnit.SECONDS))
        assertEquals(DeliveryCheckSendNowOutcome.NOT_ON, sendOutcome)
    }

    @Test fun internetChatPreStartShowsOnUntilUserTurnsItOff() {
        val dir = Files.createTempDirectory("pw-internet-pref-test").toFile()
        try {
            // Fresh install before agreeing: Off.
            CheckPrefs.agreedForTest = false
            assertFalse(CheckPrefs.internetOfflineOn(dir))

            // Fresh install after agreeing (D-122), before first start: shows On / Starts when Pathweft is on.
            CheckPrefs.agreedForTest = true
            assertTrue(CheckPrefs.internetOfflineOn(dir))
            val preStart = SettingsModel.resolveInternetState(
                running = false,
                model = InternetModel(),
                liveLabel = "Off",
                stoppedLabel = "Starts when Pathweft is on",
                offlineOn = { CheckPrefs.internetOfflineOn(dir) },
            )
            assertTrue(preStart.on)
            assertFalse(preStart.off)
            assertEquals("Starts when Pathweft is on", preStart.text)
            val preStartScreen = SettingsModel.build(
                SettingsInput(
                    running = false,
                    version = "0.3.26",
                    internetText = preStart.text,
                    internetOn = preStart.on,
                    internetAttention = preStart.attention,
                    internetOff = preStart.off,
                ),
                SettingsXmlTexts,
            )
            val internetItem = preStartScreen.items.filterIsInstance<SettingsItem.InternetToggle>().single()
            assertTrue(internetItem.on)
            assertEquals("Starts when Pathweft is on", internetItem.text)

            // While starting (PathweftService active, before the node answers with live status),
            // keep the pre-start On state so the row never flickers to Off.
            val starting = SettingsModel.resolveInternetState(
                running = true,
                model = InternetModel(),
                liveLabel = "Off",
                stoppedLabel = "Starts when Pathweft is on",
                offlineOn = { CheckPrefs.internetOfflineOn(dir) },
            )
            assertTrue(starting.on)
            assertFalse(starting.off)
            assertEquals("Starts when Pathweft is on", starting.text)

            // User explicitly turns Internet chat OFF before first start: Settings shows Off and
            // PathweftService skips internet_default_on.
            CheckPrefs.saveInternetChoice(false)
            assertTrue(CheckPrefs.isInternetOffByChoice())
            assertFalse(CheckPrefs.internetOfflineOn(dir))
            val explicitOff = SettingsModel.resolveInternetState(
                running = false,
                model = InternetModel(),
                liveLabel = "Off",
                stoppedLabel = "Starts when Pathweft is on",
                offlineOn = { CheckPrefs.internetOfflineOn(dir) },
            )
            assertFalse(explicitOff.on)
            assertTrue(explicitOff.off)
            val offScreen = SettingsModel.build(
                SettingsInput(
                    running = false,
                    version = "0.3.26",
                    internetText = explicitOff.text,
                    internetOn = explicitOff.on,
                    internetAttention = explicitOff.attention,
                    internetOff = explicitOff.off,
                ),
                SettingsXmlTexts,
            )
            val offItem = offScreen.items.filterIsInstance<SettingsItem.InternetToggle>().single()
            assertFalse(offItem.on)
            assertEquals("Off. For people far away", offItem.text)

            // If settings.json still has enabled=true (e.g. a failed internet_configure(false)),
            // Rust will connect on next start so offline status still reports On.
            File(dir, "settings.json").writeText("""{"version":1,"revision":3,"enabled":true,"enrolled":true,"relays":[]}""")
            assertTrue(CheckPrefs.internetOfflineOn(dir))
            File(dir, "settings.json").delete()

            // User turns it back ON before first start: shows On again and default_on is not blocked.
            CheckPrefs.saveInternetChoice(true)
            assertFalse(CheckPrefs.isInternetOffByChoice())
            assertTrue(CheckPrefs.internetOfflineOn(dir))

            // Upgraded user who previously enrolled and turned Internet chat off: stays Off.
            File(dir, "settings.json").writeText("""{"version":1,"revision":3,"enabled":false,"enrolled":true,"relays":[]}""")
            assertFalse(CheckPrefs.internetOfflineOn(dir))

            // User who previously enabled Internet chat (settings.json enabled=true) while stopped: shows On.
            File(dir, "settings.json").writeText("""{"version":1,"revision":3,"enabled":true,"enrolled":true,"relays":[]}""")
            assertTrue(CheckPrefs.internetOfflineOn(dir))

            // User who used "Forget internet setup": stays Off.
            File(dir, "settings.json").delete()
            File(dir, "forgotten").writeText("")
            assertFalse(CheckPrefs.internetOfflineOn(dir))

            // While running with live status, live bridge model is authoritative and offlineOn is never read.
            var offlineRead = false
            val liveOff = SettingsModel.resolveInternetState(
                running = true,
                model = InternetModel(JSONObject().put("enabled", false).put("state", "off")),
                liveLabel = "Off",
                stoppedLabel = "Starts when Pathweft is on",
                offlineOn = { offlineRead = true; true },
            )
            assertFalse(offlineRead)
            assertFalse(liveOff.on)
            assertTrue(liveOff.off)
        } finally {
            dir.deleteRecursively()
        }
    }
}
