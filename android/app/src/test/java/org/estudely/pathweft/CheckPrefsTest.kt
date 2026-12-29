package org.estudely.pathweft

import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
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
    private val defaults = JSONObject("""{"name":"Android","listen":"0.0.0.0:0","relay":true,"contacts":[],"routes":[]}""")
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
                settings = defaults,
                status = if (running) JSONObject().put("running", true).put("mailbox_client", JSONObject().put("configured", false))
                    .put("feeds", JSONObject().put("enabled", true).put("followed", 0)) else null,
                ownId = "7aaabcb2c18c" + "0".repeat(52),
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
            is SettingsItem.DeliveryCheckToggle -> it.title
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
            "Find paths by itself",
            "Protect every link",
            "Change keys as you write",
            "Show names in notifications",
            "Keep Pathweft running",
            "Testing data (required)",
            "Test direct connections",
            "Internet chat",
            "Blocked people",
            "Mailbox",
            "Feeds",
            "Your ID",
            "Log, fixed routes and raw settings",
            "Show the guide",
            "Report a person or a problem",
            "Terms of use",
            "Privacy policy",
            "Open-source licences",
        )
        assertEquals(expectedTitles, titles(off))
        assertEquals(expectedTitles, titles(starting))
        assertEquals(expectedTitles, titles(on))

        // Direct row says why while off, and Mailbox/Feeds stay visible with "Shown when Pathweft is on."
        val directOff = off.items.filterIsInstance<SettingsItem.DirectToggle>().single()
        assertTrue(directOff.on)
        assertEquals("On. Turn Pathweft on first.", directOff.text)
        assertEquals("Shown when Pathweft is on.", off.items.filterIsInstance<SettingsItem.Link>().single { it.target == SettingsTarget.MAILBOX }.text)
        assertEquals("Shown when Pathweft is on.", off.items.filterIsInstance<SettingsItem.Link>().single { it.target == SettingsTarget.FEEDS }.text)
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

    @Test fun deliverySwitchChangedWhileOffHoldsAcrossRestartAndStart() {
        TestingTelemetry.requiredForTest = false
        var running = false
        var nodeDeliveryOn = false
        var deletedOnNode = false
        val calls = mutableListOf<String>()
        val deliveryBridge = object : DeliveryCheckBridge {
            override fun isRunning() = running
            override fun checkStatus(): JSONObject {
                calls += "status"
                return JSONObject().put("ok", true).put(
                    "result", JSONObject().put("available", true).put("on", nodeDeliveryOn).put("tester", "7F3K92QD"),
                )
            }
            override fun checkSet(payload: JSONObject): JSONObject {
                nodeDeliveryOn = payload.optBoolean("on", false)
                if (payload.optBoolean("delete_results", false)) deletedOnNode = true
                calls += "set:$nodeDeliveryOn:del=${payload.optBoolean("delete_results", false)}"
                return checkStatus()
            }
            override fun checkNextUpload() = JSONObject().put("ok", true).put("result", JSONObject().put("action", "none"))
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
            override fun internetStatus() = JSONObject().put("ok", true)
        }
        val directBridge = object : DirectBridge {
            override fun isRunning() = running
            override fun status() = JSONObject().put("ok", true).put("result", JSONObject().put("available", true).put("on", false).put("state", "off"))
            override fun set(on: Boolean) = status()
            override fun testNow() = JSONObject().put("ok", false)
        }
        DeliveryCheck.bridgeForTest = deliveryBridge
        DirectCheck.bridgeForTest = directBridge

        val worker = DeliveryCheckWorker(bridgeProvider = { deliveryBridge }, appKeyProvider = { validAppKey })

        // Turn ON while Pathweft is off: zero bridge calls, saved in store.
        val onLatch = CountDownLatch(1)
        var statusOn: DeliveryCheckStatus? = null
        worker.switchOn(DeliveryCheck.buildSetPayload(on = true, deleteResults = false)) {
            statusOn = it
            onLatch.countDown()
        }
        assertTrue(onLatch.await(5, TimeUnit.SECONDS))
        assertTrue(statusOn!!.available && statusOn!!.on)
        assertTrue("no bridge call while off", calls.isEmpty())

        // Simulated restart while off: shows ON.
        assertTrue(CheckPrefs.deliveryOfflineStatus(validAppKey).on)

        // Start Pathweft: pending ON is applied to the node.
        running = true
        CheckPrefs.applyPending(deliveryBridge, directBridge)
        assertTrue(nodeDeliveryOn)
        assertFalse(CheckPrefs.isDeliveryPending())

        // Stop Pathweft, turn OFF with deleteResults=true while off, then start again.
        running = false
        val offLatch = CountDownLatch(1)
        worker.switchOff(DeliveryCheck.buildSetPayload(on = false, deleteResults = true), deleteResults = true) {
            offLatch.countDown()
        }
        assertTrue(offLatch.await(5, TimeUnit.SECONDS))
        assertFalse(CheckPrefs.deliveryOfflineStatus(validAppKey).on)

        var deleteTriggered = false
        running = true
        CheckPrefs.applyPending(deliveryBridge, directBridge) { deleteTriggered = true }
        assertFalse(nodeDeliveryOn)
        assertTrue(deletedOnNode)
        assertTrue(deleteTriggered)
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
}
