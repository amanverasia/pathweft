package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.After
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.text.SimpleDateFormat
import java.util.Base64
import java.util.Calendar
import java.util.Locale
import java.util.TimeZone
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import javax.xml.parsers.DocumentBuilderFactory

/** Loads the actual `res/values/delivery_check.xml` strings and plurals for JVM tests. */
internal object DeliveryCheckXmlTexts : DeliveryCheckTexts {
    private val strings = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/res/values/delivery_check.xml")).documentElement
        for (i in 0 until root.childNodes.length) {
            val node = root.childNodes.item(i) as? Element ?: continue
            val name = node.getAttribute("name")
            when (node.tagName) {
                "string" -> strings[name] = node.textContent
                "plurals" -> plurals[name] = (0 until node.childNodes.length)
                    .mapNotNull { node.childNodes.item(it) as? Element }
                    .associate { it.getAttribute("quantity") to it.textContent }
            }
        }
    }

    fun has(name: String): Boolean = name in strings || name in plurals

    override fun text(id: DeliveryCheckMsg, vararg args: Any): String =
        String.format(Locale.ENGLISH, strings.getValue(id.resource), *args)

    override fun plural(id: DeliveryCheckPlural, count: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, plurals.getValue(id.resource).getValue(if (count == 1) "one" else "other"), *args)
}

/** Fake bridge for "Send now" cases: configurable outcome, network and waiting reports. */
private class FakeSendNowBridge(private val uploadKey: String) : DeliveryCheckBridge {
    var outcome = "made"
    var sendNowOk = true
    var eligible = true
    var isOn = true
    var reportsWaiting = 1
    var sendNowCalls = 0
    var nextUploadCalls = 0
    var deletePending = false
    var internetReplyOk = true
    var dropNetworkAfterUpload = false
    val outcomeScript = ArrayDeque<String>()
    @Volatile var sendNowGate: CountDownLatch? = null
    val sendNowEntered = CountDownLatch(1)

    override fun isRunning() = true
    override fun checkStatus() = JSONObject().put("ok", true).put(
        "result", JSONObject().put("available", true).put("on", isOn).put("tester", "7F3K92QD")
            .put("delete_pending", deletePending),
    )
    override fun checkSet(payload: JSONObject): JSONObject {
        isOn = payload.optBoolean("on", false)
        return checkStatus()
    }
    override fun checkSendNow(): JSONObject {
        sendNowCalls++
        sendNowEntered.countDown()
        sendNowGate?.await(10, TimeUnit.SECONDS)
        if (!sendNowOk) return JSONObject().put("ok", false).put("error", "boom")
        val answer = outcomeScript.removeFirstOrNull() ?: outcome
        if (answer == "made" && reportsWaiting < 1) reportsWaiting = 1
        return JSONObject().put("ok", true).put("result", JSONObject().put("outcome", answer))
    }
    override fun checkNextUpload(): JSONObject {
        nextUploadCalls++
        if (deletePending) {
            return JSONObject().put("ok", true).put("result", JSONObject()
                .put("action", "delete")
                .put("method", "DELETE")
                .put("url", "https://checks.pathweft.com/v1/7F3K92QD")
                .put("upload_key", uploadKey))
        }
        if (reportsWaiting <= 0) {
            return JSONObject().put("ok", true).put("result", JSONObject().put("action", "none"))
        }
        return JSONObject().put("ok", true).put("result", JSONObject()
            .put("action", "put")
            .put("method", "PUT")
            .put("url", "https://checks.pathweft.com/v1/7F3K92QD/2026-12-30-0")
            .put("id", "2026-12-30-0")
            .put("upload_key", uploadKey)
            .put("bytes_base64", Base64.getEncoder().encodeToString(byteArrayOf(1))))
    }
    override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean): JSONObject {
        if (ok && deletion) deletePending = false
        if (ok && !deletion) {
            reportsWaiting = (reportsWaiting - 1).coerceAtLeast(0)
            if (dropNetworkAfterUpload) eligible = false
        }
        return checkStatus()
    }
    override fun internetStatus(): JSONObject {
        if (!internetReplyOk) return JSONObject().put("ok", false).put("error", "boom")
        return JSONObject().put("ok", true).put("result", JSONObject().put(
            "network", JSONObject().put("known", true).put("eligible", eligible)
                .put("reason", if (eligible) "ok" else "roaming"),
        ))
    }
}

private class FakeSendNowTransport : DeliveryCheckTransport {
    var ok = true
    var deleteOk = true
    var calls = 0
    val methods = mutableListOf<DeliveryCheckMethod>()
    val putResults = ArrayDeque<Boolean>()
    override fun execute(request: DeliveryCheckUploadRequest, appKey: String): Boolean {
        calls++
        methods += request.method
        return if (request.method == DeliveryCheckMethod.DELETE) {
            deleteOk
        } else {
            putResults.removeFirstOrNull() ?: ok
        }
    }
    override fun cancelActive() {}
}

class DeliveryCheckTest {
    private val validAppKey = "0123456789abcdef0123456789abcdef"
    private val validUploadKey = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
    private val utc = TimeZone.getTimeZone("UTC")

    @Before fun requireTestingDataForTests() {
        // E-120: worker uploads and required-mode rows only run while testing telemetry is required.
        DeliveryCheckKey.appKeyForTest = validAppKey
        TestingTelemetry.requiredForTest = true
    }

    @After fun clearTestingOverrides() {
        DeliveryCheckKey.appKeyForTest = null
        TestingTelemetry.requiredForTest = null
        CheckPrefs.storeForTest = null
        DeliveryCheck.bridgeForTest = null
        DirectCheck.bridgeForTest = null
    }

    private fun utcMs(year: Int, month: Int, day: Int, hour: Int, minute: Int): Long =
        Calendar.getInstance(utc).apply {
            clear()
            set(year, month - 1, day, hour, minute, 0)
        }.timeInMillis

    private fun ok(result: JSONObject): JSONObject = JSONObject().put("ok", true).put("result", result)
    private fun err(message: String): JSONObject = JSONObject().put("ok", false).put("error", message)

    // --- App key pattern ----------------------------------------------------------------------

    @Test fun appKeyPatternAcceptsOnly32LowercaseHex() {
        assertTrue(DeliveryCheckKey.isValid("0123456789abcdef0123456789abcdef"))
        assertTrue(DeliveryCheckKey.isValid("0".repeat(32)))
        assertTrue(DeliveryCheckKey.isValid("f".repeat(32)))
        assertFalse(DeliveryCheckKey.isValid(null))
        assertFalse(DeliveryCheckKey.isValid(""))
        assertFalse(DeliveryCheckKey.isValid("0".repeat(31)))
        assertFalse(DeliveryCheckKey.isValid("0".repeat(33)))
        assertFalse(DeliveryCheckKey.isValid("A".repeat(32))) // uppercase refused
        assertFalse(DeliveryCheckKey.isValid("g".repeat(32))) // non-hex refused
        assertFalse(DeliveryCheckKey.isValid("0123456789abcdef0123456789abcde "))
        assertFalse(DeliveryCheckKey.isValid("0123456789abcdef0123456789abcdef\n"))
    }

    // --- Old library answer & status parsing --------------------------------------------------

    @Test fun oldLibraryAndErrorAnswersAreNotAvailable() {
        val oldLib = DeliveryCheckStatus.parse(err("unknown native operation"), validAppKey)
        assertFalse(oldLib.available)
        assertFalse(oldLib.on)
        assertFalse(oldLib.deletePending)

        assertFalse(DeliveryCheckStatus.parse(err("node is stopped"), validAppKey).available)
        assertFalse(DeliveryCheckStatus.parse(null, validAppKey).available)
        assertFalse(DeliveryCheckStatus.parse(JSONObject(), validAppKey).available)

        // Empty or invalid app key hides the feature when off, but keeps it visible while already on
        // so a tester can always turn it off.
        val bridgeOff = ok(JSONObject().put("available", true).put("on", false))
        assertFalse(DeliveryCheckStatus.parse(bridgeOff, "").available)
        assertFalse(DeliveryCheckStatus.parse(bridgeOff, "not-hex").available)
        val bridgeOn = ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD"))
        val stillOn = DeliveryCheckStatus.parse(bridgeOn, "")
        assertTrue(stillOn.available)
        assertTrue(stillOn.on)

        // Damaged state is also unavailable.
        val damaged = ok(JSONObject().put("available", true).put("on", false).put("damaged", true))
        assertFalse(DeliveryCheckStatus.parse(damaged, validAppKey).available)
    }

    // --- Settings row texts for each state ----------------------------------------------------

    @Test fun settingsRowsInRequiredModeShowNonToggleLink() {
        TestingTelemetry.requiredForTest = true
        DeliveryCheckKey.appKeyForTest = validAppKey
        try {
            val status = DeliveryCheckStatus.parse(
                ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD").put("tester_display", "7F3K-92QD")),
                validAppKey,
            )
            val items = DeliveryCheck.settingsItems(status, DeliveryCheckXmlTexts)
            assertEquals(1, items.size)
            val row = items[0] as SettingsItem.Link
            assertEquals(SettingsTarget.DELIVERY_CHECK_SENT, row.target)
            assertEquals("Testing data (required)", row.title)
            assertTrue(row.text!!.contains("7F3K-92QD"))
        } finally {
            TestingTelemetry.requiredForTest = null
            DeliveryCheckKey.appKeyForTest = null
        }
    }

    @Test fun settingsRowsEmitNothingWhenNotRequired() {
        TestingTelemetry.requiredForTest = false
        DeliveryCheckKey.appKeyForTest = validAppKey
        try {
            assertEquals(emptyList<SettingsItem>(), DeliveryCheck.settingsItems(DeliveryCheckStatus.UNAVAILABLE, DeliveryCheckXmlTexts))
            val offStatus = DeliveryCheckStatus.parse(ok(JSONObject().put("available", true).put("on", false)), validAppKey)
            assertEquals(emptyList<SettingsItem>(), DeliveryCheck.settingsItems(offStatus, DeliveryCheckXmlTexts))
            val onStatus = DeliveryCheckStatus.parse(ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD")), validAppKey)
            assertEquals(emptyList<SettingsItem>(), DeliveryCheck.settingsItems(onStatus, DeliveryCheckXmlTexts))
        } finally {
            TestingTelemetry.requiredForTest = null
            DeliveryCheckKey.appKeyForTest = null
        }
    }

    @Test fun settingsModelPlacesRequiredDeliveryCheckBelowKeepRunningAndBeforeInternet() {
        TestingTelemetry.requiredForTest = true
        DeliveryCheckKey.appKeyForTest = validAppKey
        try {
            val onStatus = DeliveryCheckStatus.parse(
                ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD")),
                validAppKey,
            )
            val screen = SettingsModel.build(
                SettingsInput(
                    running = true,
                    version = "0.3.15",
                    deliveryCheck = onStatus,
                    deliveryCheckTexts = DeliveryCheckXmlTexts,
                ),
                SettingsXmlTexts,
            )
            val titles = screen.items.mapNotNull {
                when (it) {
                    is SettingsItem.Toggle -> it.title
                    is SettingsItem.KeepRunning -> it.title
                    is SettingsItem.InternetToggle -> it.title
                    is SettingsItem.Link -> it.title
                    else -> null
                }
            }
            // The two switches (D-96, D-129), "Keep Pathweft running", then Testing data (required), before Internet.
            assertEquals(listOf("Start by itself", "Show names in notifications", "Keep Pathweft running",
                "Testing data (required)", "Internet"), titles.take(5))
        } finally {
            TestingTelemetry.requiredForTest = null
            DeliveryCheckKey.appKeyForTest = null
        }
    }

    // --- E-120 pre-public-beta safeguard when TestingTelemetry.required is false ---------------

    @Test fun notRequiredTurnsOffNodeStateAndUploadsNothing() {
        TestingTelemetry.requiredForTest = false
        val store = MemoryCheckPrefsStore()
        CheckPrefs.storeForTest = store
        store.putBoolean("delivery_on", true)
        store.putString("delivery_tester", "7F3K-92QD")
        var nodeOn = true
        val calls = mutableListOf<String>()
        val bridge = object : DeliveryCheckBridge {
            override fun isRunning() = true
            override fun checkStatus() = ok(JSONObject().put("available", true).put("on", nodeOn).put("tester", "7F3K92QD"))
            override fun checkSet(payload: JSONObject): JSONObject {
                calls += "set:on=${payload.optBoolean("on", false)}:del=${payload.optBoolean("delete_results", false)}"
                nodeOn = payload.optBoolean("on", false)
                return checkStatus()
            }
            override fun checkNextUpload() = error("must not ask for an upload while not required")
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
            override fun internetStatus() = JSONObject().put("ok", true)
        }
        assertTrue(DeliveryCheck.turnOffSavedDeliveryIfNotRequired(bridge, attempts = 3, waitMs = 0, sleeper = { true }))
        assertFalse("node state is off", nodeOn)
        assertEquals(listOf("set:on=false:del=false"), calls)
        assertEquals(false, store.getBoolean("delivery_on"))
        assertNull(store.getString("delivery_tester"))

        // The worker uploads nothing while not required, even if a status still says on.
        nodeOn = true
        var transportCalls = 0
        var nextUploadCalls = 0
        val uploadBridge = object : DeliveryCheckBridge {
            override fun isRunning() = true
            override fun checkStatus() = ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD"))
            override fun checkSet(payload: JSONObject) = checkStatus()
            override fun checkNextUpload(): JSONObject { nextUploadCalls++; return ok(JSONObject().put("action", "put")) }
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
            override fun internetStatus() = ok(JSONObject().put("network", JSONObject().put("known", true).put("eligible", true).put("reason", "ok")))
        }
        val transport = object : DeliveryCheckTransport {
            override fun execute(request: DeliveryCheckUploadRequest, appKey: String): Boolean {
                transportCalls++
                return true
            }
            override fun cancelActive() {}
        }
        val executor = Executors.newSingleThreadScheduledExecutor()
        try {
            val worker = DeliveryCheckWorker(
                bridgeProvider = { uploadBridge },
                transport = transport,
                appKeyProvider = { validAppKey },
                nowMs = { 10_000L },
                sleeper = { true },
                executor = executor,
            )
            worker.runRoundSafely()
        } finally {
            executor.shutdownNow()
        }
        assertEquals(0, transportCalls)
        assertEquals(0, nextUploadCalls)
    }

    @Test fun notRequiredRetriesWhenFirstAttemptsFailAndAfterARestart() {
        TestingTelemetry.requiredForTest = false
        CheckPrefs.storeForTest = MemoryCheckPrefsStore()
        var nodeOn = true
        var refusals = 2
        var setCalls = 0
        val bridge = object : DeliveryCheckBridge {
            override fun isRunning() = true
            override fun checkStatus() = ok(JSONObject().put("available", true).put("on", nodeOn))
            override fun checkSet(payload: JSONObject): JSONObject {
                setCalls++
                if (refusals > 0) {
                    refusals--
                    return JSONObject().put("ok", false).put("error", "check:busy")
                }
                nodeOn = payload.optBoolean("on", false)
                return checkStatus()
            }
            override fun checkNextUpload() = ok(JSONObject().put("action", "none"))
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
            override fun internetStatus() = JSONObject().put("ok", true)
        }
        val sleeps = mutableListOf<Long>()
        assertTrue(DeliveryCheck.turnOffSavedDeliveryIfNotRequired(bridge, attempts = 5, waitMs = 7, sleeper = { sleeps += it; true }))
        assertFalse(nodeOn)
        assertEquals(3, setCalls)
        assertEquals(listOf(7L, 7L), sleeps)

        // A later start (restart) still sees node state saved on and turns it off.
        nodeOn = true
        refusals = 0
        setCalls = 0
        assertTrue(DeliveryCheck.turnOffSavedDeliveryIfNotRequired(bridge, attempts = 3, waitMs = 0, sleeper = { true }))
        assertFalse(nodeOn)
        assertEquals(1, setCalls)
    }

    @Test fun notRequiredReadStatusNeverStoresOnAgain() {
        TestingTelemetry.requiredForTest = false
        val store = MemoryCheckPrefsStore()
        CheckPrefs.storeForTest = store
        store.putBoolean("delivery_on", true)
        store.putString("delivery_tester", "7F3K-92QD")
        DeliveryCheck.bridgeForTest = object : DeliveryCheckBridge {
            override fun isRunning() = true
            override fun checkStatus() = ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD").put("tester_display", "7F3K-92QD"))
            override fun checkSet(payload: JSONObject) = checkStatus()
            override fun checkNextUpload() = ok(JSONObject().put("action", "none"))
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
            override fun internetStatus() = JSONObject().put("ok", true)
        }
        val latch = CountDownLatch(1)
        var status: DeliveryCheckStatus? = null
        DeliveryCheck.readStatus {
            status = it
            latch.countDown()
        }
        assertTrue(latch.await(5, TimeUnit.SECONDS))
        assertFalse("not-required status is not shown as on", status!!.on)
        assertEquals(false, store.getBoolean("delivery_on"))
        assertNull(store.getString("delivery_tester"))
    }

    @Test fun requiredModeLeavesTheNodeOnAndDoesNotTurnItOff() {
        val calls = mutableListOf<String>()
        val bridge = object : DeliveryCheckBridge {
            override fun isRunning() = true
            override fun checkStatus() = ok(JSONObject().put("available", true).put("on", true))
            override fun checkSet(payload: JSONObject): JSONObject {
                calls += "set"
                return checkStatus()
            }
            override fun checkNextUpload() = ok(JSONObject().put("action", "none"))
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
            override fun internetStatus() = JSONObject().put("ok", true)
        }
        assertTrue(DeliveryCheck.turnOffSavedDeliveryIfNotRequired(bridge, attempts = 3, waitMs = 0, sleeper = { true }))
        assertTrue("required mode leaves the node alone", calls.isEmpty())
    }

    // --- Network rule (reusing bridge decision) -----------------------------------------------

    @Test fun networkRuleRequiresKnownEligibleOkFromBridge() {
        fun net(known: Boolean, eligible: Boolean, reason: String) =
            JSONObject().put("network", JSONObject().put("known", known).put("eligible", eligible).put("reason", reason))

        assertTrue(DeliveryCheckNetwork.isEligible(net(true, true, "ok")))
        assertFalse(DeliveryCheckNetwork.isEligible(null))
        assertFalse(DeliveryCheckNetwork.isEligible(JSONObject()))
        assertFalse(DeliveryCheckNetwork.isEligible(net(false, true, "ok")))
        assertFalse(DeliveryCheckNetwork.isEligible(net(true, false, "ok")))
        for (reason in listOf("no_network", "blocked", "captive", "not_validated", "suspended", "roaming")) {
            assertFalse(reason, DeliveryCheckNetwork.isEligible(net(true, false, reason)))
            assertFalse("$reason even if eligible flag corrupted", DeliveryCheckNetwork.isEligible(net(true, true, reason)))
        }
    }

    // --- Backoff pauses -----------------------------------------------------------------------

    @Test fun backoffPausesAre15Min1H6HNextDayAndResetOnSuccessOrFreshDelete() {
        val backoff = DeliveryCheckBackoff()
        val t0 = 1_000_000L
        assertTrue(backoff.canRun(t0))

        assertEquals(15L * 60_000L, backoff.onFailure(t0))
        assertFalse(backoff.canRun(t0 + 15L * 60_000L - 1))
        assertTrue(backoff.canRun(t0 + 15L * 60_000L))

        val t1 = t0 + 15L * 60_000L
        assertEquals(60L * 60_000L, backoff.onFailure(t1))
        assertFalse(backoff.canRun(t1 + 60L * 60_000L - 1))
        assertTrue(backoff.canRun(t1 + 60L * 60_000L))

        val t2 = t1 + 60L * 60_000L
        assertEquals(6L * 60L * 60_000L, backoff.onFailure(t2))
        assertFalse(backoff.canRun(t2 + 6L * 60L * 60_000L - 1))
        assertTrue(backoff.canRun(t2 + 6L * 60L * 60_000L))

        val t3 = t2 + 6L * 60L * 60_000L
        assertEquals(24L * 60L * 60_000L, backoff.onFailure(t3))
        assertEquals(24L * 60L * 60_000L, backoff.onFailure(t3 + 24L * 60L * 60_000L))

        // Reset on success
        backoff.onSuccess()
        assertTrue(backoff.canRun(t3))
        assertEquals(15L * 60_000L, backoff.onFailure(t3))

        // Reset on fresh deletion
        backoff.reset()
        assertTrue(backoff.canRun(t3))
    }

    // --- Header and host checks ---------------------------------------------------------------

    @Test fun transportValidatesHostSchemePortPathAndHeaders() {
        val put = DeliveryCheckUploadRequest(
            method = DeliveryCheckMethod.PUT,
            url = "https://checks.pathweft.com/v1/7F3K92QD/2026-12-30-0",
            uploadKey = validUploadKey,
            id = "2026-12-30-0",
            body = byteArrayOf(1, 2, 3),
        )
        val validated = HttpsDeliveryCheckTransport.validate(put, validAppKey)
        assertNotNull(validated)
        assertEquals("PUT", validated!!.method)
        assertEquals("Bearer $validUploadKey", validated.headers["Authorization"])
        assertEquals(validAppKey, validated.headers["X-Pathweft-App"])
        assertEquals("application/octet-stream", validated.headers["Content-Type"])

        val del = DeliveryCheckUploadRequest(
            method = DeliveryCheckMethod.DELETE,
            url = "https://checks.pathweft.com/v1/7F3K92QD",
            uploadKey = validUploadKey,
            id = null,
            body = null,
        )
        val validatedDel = HttpsDeliveryCheckTransport.validate(del, validAppKey)
        assertNotNull(validatedDel)
        assertEquals("DELETE", validatedDel!!.method)
        assertEquals("Bearer $validUploadKey", validatedDel.headers["Authorization"])
        assertEquals(validAppKey, validatedDel.headers["X-Pathweft-App"])

        // Reject http, wrong host, custom port, query string, path traversal, header injection, bad app key, oversized body.
        assertNull(HttpsDeliveryCheckTransport.validate(put.copy(url = "http://checks.pathweft.com/v1/7F3K92QD/2026-12-30-0"), validAppKey))
        assertNull(HttpsDeliveryCheckTransport.validate(put.copy(url = "https://evil.example/v1/7F3K92QD/2026-12-30-0"), validAppKey))
        assertNull(HttpsDeliveryCheckTransport.validate(put.copy(url = "https://checks.pathweft.com.evil.example/v1/7F3K92QD/2026-12-30-0"), validAppKey))
        assertNull(HttpsDeliveryCheckTransport.validate(put.copy(url = "https://checks.pathweft.com:8443/v1/7F3K92QD/2026-12-30-0"), validAppKey))
        assertNull(HttpsDeliveryCheckTransport.validate(put.copy(url = "https://checks.pathweft.com/v1/7F3K92QD?x=1"), validAppKey))
        assertNull(HttpsDeliveryCheckTransport.validate(put.copy(url = "https://checks.pathweft.com/v1/../other"), validAppKey))
        assertNull(HttpsDeliveryCheckTransport.validate(put.copy(url = "https://user@checks.pathweft.com/v1/7F3K92QD/2026-12-30-0"), validAppKey))
        assertNull(HttpsDeliveryCheckTransport.validate(put.copy(uploadKey = "abc\r\nX-Evil: 1"), validAppKey))
        assertNull(HttpsDeliveryCheckTransport.validate(put, ""))
        assertNull(HttpsDeliveryCheckTransport.validate(put.copy(body = ByteArray(64 * 1024 + 1)), validAppKey))
    }

    // --- One-at-a-time, max 9 per round, 1s spacing, and DELETE strictly after PUT ends -------

    @Test fun workerRunsOneAtATimeCancelsPutBeforeDeleteAndTriesFreshDeleteAtOnce() {
        val events = CopyOnWriteArrayList<String>()
        val inFlight = AtomicInteger(0)
        val maxConcurrent = AtomicInteger(0)
        val putStarted = CountDownLatch(1)
        val putCancelled = CountDownLatch(1)
        val deleteDone = CountDownLatch(1)

        var pendingDelete = false
        var isOn = true
        var reportsRemaining = 1

        val fakeBridge = object : DeliveryCheckBridge {
            override fun isRunning() = true
            override fun checkStatus() = ok(
                JSONObject()
                    .put("available", true)
                    .put("on", isOn)
                    .put("tester", "7F3K92QD")
                    .put("delete_pending", pendingDelete)
            )
            override fun checkSet(payload: JSONObject): JSONObject {
                isOn = payload.optBoolean("on", false)
                pendingDelete = !isOn && payload.optBoolean("delete_results", false)
                events += "check_set:on=$isOn:del=$pendingDelete"
                return checkStatus()
            }
            override fun checkNextUpload(): JSONObject {
                if (pendingDelete) {
                    return ok(
                        JSONObject()
                            .put("action", "delete")
                            .put("method", "DELETE")
                            .put("url", "https://checks.pathweft.com/v1/7F3K92QD")
                            .put("upload_key", validUploadKey)
                    )
                }
                if (reportsRemaining > 0) {
                    return ok(
                        JSONObject()
                            .put("action", "put")
                            .put("method", "PUT")
                            .put("url", "https://checks.pathweft.com/v1/7F3K92QD/2026-12-30-0")
                            .put("id", "2026-12-30-0")
                            .put("upload_key", validUploadKey)
                            .put("bytes_base64", Base64.getEncoder().encodeToString(byteArrayOf(7, 8, 9)))
                    )
                }
                return ok(JSONObject().put("action", "none"))
            }
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean): JSONObject {
                events += "check_uploaded:del=$deletion:ok=$ok"
                if (ok) {
                    if (deletion) {
                        pendingDelete = false
                        deleteDone.countDown()
                    } else {
                        reportsRemaining = (reportsRemaining - 1).coerceAtLeast(0)
                    }
                }
                return checkStatus()
            }
            override fun internetStatus() = ok(
                JSONObject().put("network", JSONObject().put("known", true).put("eligible", true).put("reason", "ok"))
            )
        }

        val fakeTransport = object : DeliveryCheckTransport {
            override fun execute(request: DeliveryCheckUploadRequest, appKey: String): Boolean {
                val now = inFlight.incrementAndGet()
                maxConcurrent.accumulateAndGet(now, Math::max)
                try {
                    if (request.method == DeliveryCheckMethod.PUT) {
                        events += "put_start"
                        putStarted.countDown()
                        // Simulate a slow PUT that aborts when cancelActive() is called.
                        putCancelled.await(5, TimeUnit.SECONDS)
                        events += "put_end"
                        return false
                    } else {
                        events += "delete_start"
                        assertEquals("https://checks.pathweft.com/v1/7F3K92QD", request.url)
                        assertEquals(validAppKey, appKey)
                        events += "delete_end"
                        return true
                    }
                } finally {
                    inFlight.decrementAndGet()
                }
            }

            override fun cancelActive() {
                events += "cancel_active"
                putCancelled.countDown()
            }
        }

        val executor = Executors.newSingleThreadScheduledExecutor()
        var clock = 10_000L
        val worker = DeliveryCheckWorker(
            bridgeProvider = { fakeBridge },
            transport = fakeTransport,
            appKeyProvider = { validAppKey },
            nowMs = { clock },
            sleeper = { true },
            executor = executor,
        )
        // Put the worker into an active backoff pause first? No, start the PUT first, then simulate failure pause later.
        try {
            // Start a PUT on the worker executor.
            executor.execute { worker.runRoundSafely() }
            assertTrue("PUT should start", putStarted.await(5, TimeUnit.SECONDS))

            // Even if backoff had a 6-hour pause, fresh switchOff(deleteResults=true) must cancel PUT and run DELETE at once.
            worker.backoffForTest().onFailure(clock)
            worker.backoffForTest().onFailure(clock)
            worker.backoffForTest().onFailure(clock)
            assertFalse(worker.backoffForTest().canRun(clock))

            val offCallback = CountDownLatch(1)
            worker.switchOff(
                DeliveryCheck.buildSetPayload(on = false, deleteResults = true, nowMs = clock, timeZone = utc),
                deleteResults = true,
            ) { offCallback.countDown() }

            assertTrue("switchOff callback", offCallback.await(5, TimeUnit.SECONDS))
            assertTrue("DELETE should finish immediately", deleteDone.await(5, TimeUnit.SECONDS))
            assertEquals("strictly one request at a time", 1, maxConcurrent.get())
            val putEndIdx = events.indexOf("put_end")
            val checkSetIdx = events.indexOf("check_set:on=false:del=true")
            val delStartIdx = events.indexOf("delete_start")
            assertTrue("PUT ended before check_set: $events", putEndIdx in 0 until checkSetIdx)
            assertTrue("check_set ran before DELETE: $events", checkSetIdx < delStartIdx)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test fun workerCapsRoundAt9RequestsWith1SecondSpacingAndStopsOnNone() {
        var remaining = 12
        val sleeps = mutableListOf<Long>()
        val executedIds = mutableListOf<String>()
        val fakeBridge = object : DeliveryCheckBridge {
            override fun isRunning() = true
            override fun checkStatus() = ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD"))
            override fun checkSet(payload: JSONObject) = checkStatus()
            override fun checkNextUpload(): JSONObject {
                if (remaining <= 0) return ok(JSONObject().put("action", "none"))
                val id = "2026-12-30-$remaining"
                return ok(
                    JSONObject()
                        .put("action", "put")
                        .put("method", "PUT")
                        .put("url", "https://checks.pathweft.com/v1/7F3K92QD/$id")
                        .put("id", id)
                        .put("upload_key", validUploadKey)
                        .put("bytes_base64", Base64.getEncoder().encodeToString(byteArrayOf(1)))
                )
            }
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean): JSONObject {
                if (ok) remaining--
                return checkStatus()
            }
            override fun internetStatus() = ok(
                JSONObject().put("network", JSONObject().put("known", true).put("eligible", true).put("reason", "ok"))
            )
        }
        val fakeTransport = object : DeliveryCheckTransport {
            override fun execute(request: DeliveryCheckUploadRequest, appKey: String): Boolean {
                executedIds += request.id!!
                return true
            }
            override fun cancelActive() {}
        }
        val executor = Executors.newSingleThreadScheduledExecutor()
        try {
            val worker = DeliveryCheckWorker(
                bridgeProvider = { fakeBridge },
                transport = fakeTransport,
                appKeyProvider = { validAppKey },
                nowMs = { 50_000L },
                sleeper = { ms -> sleeps += ms; true },
                executor = executor,
            )
            worker.runRoundSafely()
            assertEquals("capped at 9 requests per round", 9, executedIds.size)
            assertEquals("8 one-second pauses between 9 requests", List(8) { 1_000L }, sleeps)

            // Second round finishes the remaining 3 and stops on "none".
            executedIds.clear()
            sleeps.clear()
            worker.runRoundSafely()
            assertEquals(3, executedIds.size)
            assertEquals(List(2) { 1_000L }, sleeps)
        } finally {
            executor.shutdownNow()
        }
    }

    // --- Report formatting & missing field tolerance ------------------------------------------

    @Test fun reportFormatsInPlainWordsAndToleratesMissingFields() {
        val now = utcMs(2026, 12, 30, 10, 0)
        val sent = JSONArray()
            .put(JSONObject().put("day", "2026-12-29").put("over", "bluetooth").put("left", 100).put("receipt", 104).put("result", "delivered"))
            .put(JSONObject().put("day", "2026-12-29").put("over", "lan").put("left", 200).put("receipt", 206).put("result", "delivered"))
            .put(JSONObject().put("day", "2026-12-29").put("over", "internet").put("left", 300).put("receipt", 321).put("result", "delivered"))
            .put(JSONObject().put("day", "2026-12-29").put("result", "expired").put("failure", "no_route"))
        val got = JSONArray()
            .put(JSONObject().put("from", "Q8MZ41TA").put("seq", 1).put("at", 500))
            .put(JSONObject().put("from", "Q8MZ41TA").put("seq", 2).put("at", 600))
        val report = JSONObject()
            .put("v", 1)
            .put("tester", "7F3K92QD")
            .put("app", "0.3.15 (18)")
            .put("phone", "motorola moto g52")
            .put("android", "17")
            .put("day", "2026-12-30")
            .put("sent", sent)
            .put("got", got)
        val status = DeliveryCheckStatus.parse(
            ok(
                JSONObject()
                    .put("available", true)
                    .put("on", true)
                    .put("tester", "7F3K92QD")
                    .put("tester_display", "7F3K-92QD")
                    .put("taking_part", JSONArray().put("id_bea").put("id_chen"))
                    .put("not_taking_part", JSONArray().put("id_eli_1234567890"))
                    .put("last_report", report)
            ),
            validAppKey,
        )
        val view = DeliveryCheckFormat.formatReport(
            status = status,
            contactNamesById = mapOf("id_bea" to "Bea", "id_chen" to "Chen"),
            appVersion = "0.3.15",
            phoneModel = "motorola moto g52",
            androidVersion = "17",
            nowMs = now,
            timeZone = utc,
            texts = DeliveryCheckXmlTexts,
        )
        assertEquals("Test number 7F3K-92QD · Pathweft 0.3.15 · motorola moto g52 · Android 17", view.header)
        assertTrue(view.sentParagraph, "In the last report: sent 4 test messages yesterday." in view.sentParagraph)
        assertTrue(view.sentParagraph, "3 arrived: 2 by Bluetooth or Wi-Fi (median 5 s), 1 by internet relay (median 21 s)." in view.sentParagraph)
        assertTrue(view.sentParagraph, "1 did not arrive within 24 h (no path found)." in view.sentParagraph)
        assertEquals("Received 2 test messages.", view.receivedParagraph)
        assertTrue(view.participantsParagraph, "Taking part with: Bea, Chen (names as on this phone, never sent)." in view.participantsParagraph)
        assertTrue(view.participantsParagraph, "Not taking part: id_eli_12345… (not reached yet, has an older version, or turned it off)." in view.participantsParagraph)

        // Missing fields in last_report do not throw and still produce readable text.
        val sparseStatus = DeliveryCheckStatus.parse(
            ok(JSONObject().put("available", true).put("on", true).put("last_report", JSONObject().put("sent", JSONArray().put(JSONObject())))),
            validAppKey,
        )
        val sparseView = DeliveryCheckFormat.formatReport(
            status = sparseStatus,
            contactNamesById = emptyMap(),
            appVersion = "0.3.15",
            phoneModel = "Pixel 9a",
            androidVersion = "17",
            nowMs = now,
            timeZone = utc,
            texts = DeliveryCheckXmlTexts,
        )
        assertTrue(sparseView.header, "Pathweft 0.3.15" in sparseView.header)
        assertTrue(sparseView.sentParagraph.isNotEmpty())
        assertEquals("It had no new test messages from others.", sparseView.receivedParagraph)
    }

    /** E-101: after an update the header names what runs now, not what made the last report. */
    @Test
    fun headerAfterAnUpdateShowsTheValuesOfNow() {
        val report = JSONObject().put("tester", "7F3K92QD").put("app", "0.3.16 (19)")
            .put("phone", "motorola moto g52").put("android", "16").put("day", "2026-12-20")
            .put("sent", JSONArray()).put("got", JSONArray())
        val status = DeliveryCheckStatus.parse(
            ok(JSONObject().put("available", true).put("on", true).put("last_report", report)),
            validAppKey,
        )
        val view = DeliveryCheckFormat.formatReport(
            status = status,
            contactNamesById = emptyMap(),
            appVersion = "0.3.19",
            phoneModel = "motorola moto g52",
            androidVersion = "17",
            nowMs = 0,
            timeZone = TimeZone.getTimeZone("UTC"),
            texts = DeliveryCheckXmlTexts,
        )
        assertEquals("Test number 7F3K-92QD · Pathweft 0.3.19 · motorola moto g52 · Android 17", view.header)
    }

    @Test
    fun deviceValuesAreWhatTheNodeReads() {
        val values = DeliveryCheck.deviceValues(
            nowMs = 0,
            timeZone = TimeZone.getTimeZone("Asia/Kolkata"),
            phoneModel = "Pixel 9a",
            androidVersion = "17",
            appVersion = "0.3.19 (22)",
        )
        assertEquals(setOf("utc_offset_secs", "phone_model", "android_version", "app_version"), values.keys().asSequence().toSet())
        assertEquals(19_800, values.getInt("utc_offset_secs"))
        assertEquals("0.3.19 (22)", values.getString("app_version"))
    }

    /** E-96: a report holds only what finished since the one before, so it never speaks for the whole day. */
    @Test fun anEmptyReportSpeaksForTheReportOnly() {
        val status = DeliveryCheckStatus.parse(
            ok(JSONObject().put("available", true).put("on", true)
                .put("last_report", JSONObject().put("day", "2026-12-24").put("sent", JSONArray()).put("got", JSONArray()))),
            validAppKey,
        )
        val view = DeliveryCheckFormat.formatReport(
            status = status,
            contactNamesById = emptyMap(),
            appVersion = "0.3.19",
            phoneModel = "Pixel 9a",
            androidVersion = "17",
            nowMs = 0L,
            timeZone = utc,
            texts = DeliveryCheckXmlTexts,
        )
        assertEquals("The last report had no finished test messages of yours to add.", view.sentParagraph)
        assertEquals("It had no new test messages from others.", view.receivedParagraph)
    }

    /** The Results sentences for these sent rows, seen on 24 December 2026. */
    private fun resultsFor(vararg rows: JSONObject): String {
        val report = JSONObject().put("day", "2026-12-24").put("got", JSONArray())
            .put("sent", JSONArray(rows.toList()))
        return DeliveryCheckFormat.formatReport(
            status = DeliveryCheckStatus.parse(
                ok(JSONObject().put("available", true).put("on", true).put("last_report", report)),
                validAppKey,
            ),
            contactNamesById = emptyMap(),
            appVersion = "0.3.19",
            phoneModel = "Pixel 9a",
            androidVersion = "17",
            nowMs = SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.US).apply { timeZone = utc }.parse("2026-12-24 12:00")!!.time,
            timeZone = utc,
            texts = DeliveryCheckXmlTexts,
        ).sentParagraph
    }

    private fun row(day: String, result: String, failure: String? = null): JSONObject =
        JSONObject().put("day", day).put("result", result).apply { failure?.let { put("failure", it) } }

    @Test fun testsOfSeveralDaysAreNotGivenOneDay() {
        assertEquals(
            "In the last report: sent 2 test messages. 2 arrived: 2 by another path.",
            resultsFor(row("2026-12-22", "delivered"), row("2026-12-23", "delivered")),
        )
        // A skipped test of another day does not take the day from the sent one.
        assertEquals(
            "In the last report: sent 1 test message yesterday. 1 arrived: 1 by another path. 1 skipped (no free place).",
            resultsFor(row("2026-12-23", "delivered"), row("2026-12-22", "skipped", "probe_places_full")),
        )
    }

    @Test fun skippedTestsAreNotCountedAsSentAndNameTheirReason() {
        assertEquals(
            "In the last report: no test message was sent. 2 skipped (the previous test message was still waiting). " +
                "1 skipped (a test from the button was in the way). 1 skipped (could not be queued).",
            resultsFor(
                row("2026-12-24", "skipped", "previous_probe_waiting"),
                row("2026-12-24", "skipped", "previous_probe_waiting"),
                row("2026-12-24", "skipped", "button_test_waiting"),
                row("2026-12-24", "skipped", "queue_failed"),
            ),
        )
    }

    @Test fun aButtonTestThatNeverWentOutIsNotCountedAsSent() {
        fun button(failure: String) = row("2026-12-24", "expired", failure).put("by", "button")
        assertEquals(
            "In the last report: no test message was sent. 1 not sent (no free place). 1 not sent (no path found).",
            resultsFor(button("probe_places_full"), button("no_route")),
        )
        // One that did leave and did not arrive is still a sent one.
        assertEquals(
            "In the last report: sent 1 test message today. 1 did not arrive within 24 h (no path found). " +
                "1 not sent (no free place).",
            resultsFor(button("no_route").put("left", 100), button("probe_places_full")),
        )
    }

    @Test fun workerSkipsIneligibleNetworkWithoutBackoffAndNeverThrows() {
        var transportCalls = 0
        val fakeBridge = object : DeliveryCheckBridge {
            override fun isRunning() = true
            override fun checkStatus() = ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD"))
            override fun checkSet(payload: JSONObject) = checkStatus()
            override fun checkNextUpload() = error("should not ask next upload on roaming network")
            override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = checkStatus()
            override fun internetStatus() = ok(
                JSONObject().put("network", JSONObject().put("known", true).put("eligible", false).put("reason", "roaming"))
            )
        }
        val fakeTransport = object : DeliveryCheckTransport {
            override fun execute(request: DeliveryCheckUploadRequest, appKey: String): Boolean {
                transportCalls++
                return true
            }
            override fun cancelActive() {}
        }
        val executor = Executors.newSingleThreadScheduledExecutor()
        try {
            val worker = DeliveryCheckWorker(
                bridgeProvider = { fakeBridge },
                transport = fakeTransport,
                appKeyProvider = { validAppKey },
                nowMs = { 100_000L },
                sleeper = { true },
                executor = executor,
            )
            worker.runRoundSafely()
            assertEquals(0, transportCalls)
            assertEquals(0, worker.backoffForTest().failureCount())

            // Even if bridge throws, worker catches everything and never throws out.
            val throwingWorker = DeliveryCheckWorker(
                bridgeProvider = {
                    object : DeliveryCheckBridge {
                        override fun isRunning() = true
                        override fun checkStatus() = throw RuntimeException("boom")
                        override fun checkSet(payload: JSONObject) = throw RuntimeException("boom")
                        override fun checkNextUpload() = throw RuntimeException("boom")
                        override fun checkUploaded(id: String?, deletion: Boolean, ok: Boolean) = throw RuntimeException("boom")
                        override fun internetStatus() = throw RuntimeException("boom")
                    }
                },
                transport = fakeTransport,
                appKeyProvider = { validAppKey },
                nowMs = { 100_000L },
                sleeper = { true },
                executor = executor,
            )
            throwingWorker.runRoundSafely()
        } finally {
            executor.shutdownNow()
        }
    }

    // --- "Send now" worker ----------------------------------------------------------------------

    private fun sendNowWorker(
        bridge: FakeSendNowBridge,
        transport: FakeSendNowTransport,
        executor: java.util.concurrent.ScheduledExecutorService,
        clock: () -> Long = { 50_000L },
    ) = DeliveryCheckWorker(
        bridgeProvider = { bridge },
        transport = transport,
        appKeyProvider = { validAppKey },
        nowMs = clock,
        sleeper = { true },
        executor = executor,
    )

    private fun awaitSendNow(worker: DeliveryCheckWorker): DeliveryCheckSendNowOutcome {
        val latch = CountDownLatch(1)
        var result: DeliveryCheckSendNowOutcome? = null
        assertTrue("send-now accepted", worker.sendNow { outcome -> result = outcome; latch.countDown() })
        assertTrue("send-now finished", latch.await(10, TimeUnit.SECONDS))
        return result!!
    }

    @Test fun sendNowMapsEveryOutcomeAndRunsOneNormalRound() {
        fun runCase(
            outcome: String,
            eligible: Boolean,
            transportOk: Boolean,
            reportsWaiting: Int,
            sendNowOk: Boolean = true,
        ): Triple<DeliveryCheckSendNowOutcome, Int, Int> {
            val bridge = FakeSendNowBridge(validUploadKey).apply {
                this.outcome = outcome
                this.eligible = eligible
                this.reportsWaiting = reportsWaiting
                this.sendNowOk = sendNowOk
            }
            val transport = FakeSendNowTransport().apply { ok = transportOk }
            val executor = Executors.newSingleThreadScheduledExecutor()
            try {
                val result = awaitSendNow(sendNowWorker(bridge, transport, executor))
                return Triple(result, transport.calls, bridge.nextUploadCalls)
            } finally {
                executor.shutdownNow()
            }
        }

        // Made or waiting, then uploaded by the round: Sent.
        val (sentMade, sentMadeCalls, _) = runCase("made", eligible = true, transportOk = true, reportsWaiting = 1)
        assertEquals(DeliveryCheckSendNowOutcome.SENT, sentMade)
        assertEquals(1, sentMadeCalls)
        val (sentWaiting, _, _) = runCase("waiting", eligible = true, transportOk = true, reportsWaiting = 1)
        assertEquals(DeliveryCheckSendNowOutcome.SENT, sentWaiting)

        // Made but no allowed network: nothing is uploaded, the report waits for the next round.
        val (noNet, noNetCalls, _) = runCase("made", eligible = false, transportOk = true, reportsWaiting = 1)
        assertEquals(DeliveryCheckSendNowOutcome.NO_NETWORK, noNet)
        assertEquals(0, noNetCalls)

        // Made but the upload itself fails.
        val (failed, failedCalls, _) = runCase("waiting", eligible = true, transportOk = false, reportsWaiting = 1)
        assertEquals(DeliveryCheckSendNowOutcome.UPLOAD_FAILED, failed)
        assertEquals(1, failedCalls)

        // Nothing new and the daily limit are reported as themselves, even with no network.
        val (nothingNew, _, _) = runCase("nothing_new", eligible = false, transportOk = true, reportsWaiting = 0)
        assertEquals(DeliveryCheckSendNowOutcome.NOTHING_NEW, nothingNew)
        val (limit, _, _) = runCase("limit", eligible = false, transportOk = true, reportsWaiting = 0)
        assertEquals(DeliveryCheckSendNowOutcome.LIMIT, limit)

        // Switch off (unavailable from the node): no round runs at all.
        val (notOn, notOnCalls, notOnNext) = runCase("unavailable", eligible = true, transportOk = true, reportsWaiting = 1)
        assertEquals(DeliveryCheckSendNowOutcome.CHECK_OFF, notOn)
        assertEquals(0, notOnCalls)
        assertEquals(0, notOnNext)

        // A bridge error reply is a failed send, not a silent success.
        val (bridgeError, _, _) = runCase("made", eligible = true, transportOk = true, reportsWaiting = 1, sendNowOk = false)
        assertEquals(DeliveryCheckSendNowOutcome.UPLOAD_FAILED, bridgeError)
    }

    @Test fun sendNowClearsTheFailurePauseBeforeAskingTheNode() {
        val bridge = FakeSendNowBridge(validUploadKey).apply {
            outcome = "nothing_new"
            reportsWaiting = 0
        }
        val transport = FakeSendNowTransport()
        val executor = Executors.newSingleThreadScheduledExecutor()
        try {
            var clock = 100_000L
            val worker = sendNowWorker(bridge, transport, executor) { clock }
            worker.backoffForTest().onFailure(clock)
            worker.backoffForTest().onFailure(clock)
            assertFalse(worker.backoffForTest().canRun(clock))
            assertEquals(DeliveryCheckSendNowOutcome.NOTHING_NEW, awaitSendNow(worker))
            // The pause is gone even though nothing was uploaded (no success to reset it).
            assertTrue(worker.backoffForTest().canRun(clock))
            assertEquals(0, worker.backoffForTest().failureCount())
        } finally {
            executor.shutdownNow()
        }
    }

    @Test fun sendNowDoubleTapSendsOnceAndTheNextPressAfterwardsWorks() {
        val bridge = FakeSendNowBridge(validUploadKey).apply {
            outcome = "made"
            reportsWaiting = 1
            sendNowGate = CountDownLatch(1)
        }
        val transport = FakeSendNowTransport()
        val executor = Executors.newSingleThreadScheduledExecutor()
        try {
            val worker = sendNowWorker(bridge, transport, executor)
            val latch = CountDownLatch(1)
            var result: DeliveryCheckSendNowOutcome? = null
            assertTrue(worker.sendNow { outcome -> result = outcome; latch.countDown() })
            assertTrue("node reached", bridge.sendNowEntered.await(10, TimeUnit.SECONDS))
            // Second tap while the first still runs: refused at once, nothing queued twice.
            assertFalse(worker.sendNow { })
            bridge.sendNowGate!!.countDown()
            assertTrue(latch.await(10, TimeUnit.SECONDS))
            assertEquals(DeliveryCheckSendNowOutcome.SENT, result)
            assertEquals(1, bridge.sendNowCalls)
            assertEquals(1, transport.calls)
            // After it finished, a fresh press works again.
            bridge.reportsWaiting = 1
            assertEquals(DeliveryCheckSendNowOutcome.SENT, awaitSendNow(worker))
            assertEquals(2, bridge.sendNowCalls)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test fun sendNowAbortsWhenTheSwitchGoesOffMeanwhile() {
        val bridge = FakeSendNowBridge(validUploadKey).apply {
            outcome = "made"
            reportsWaiting = 1
            sendNowGate = CountDownLatch(1)
        }
        val transport = FakeSendNowTransport()
        val executor = Executors.newSingleThreadScheduledExecutor()
        try {
            val worker = sendNowWorker(bridge, transport, executor)
            val latch = CountDownLatch(1)
            var result: DeliveryCheckSendNowOutcome? = null
            assertTrue(worker.sendNow { outcome -> result = outcome; latch.countDown() })
            assertTrue("node reached", bridge.sendNowEntered.await(10, TimeUnit.SECONDS))
            val offLatch = CountDownLatch(1)
            worker.switchOff(
                DeliveryCheck.buildSetPayload(on = false, deleteResults = false, nowMs = 50_000L, timeZone = utc),
                deleteResults = false,
            ) { offLatch.countDown() }
            bridge.sendNowGate!!.countDown()
            assertTrue("send-now finished", latch.await(10, TimeUnit.SECONDS))
            assertTrue("switch-off finished", offLatch.await(10, TimeUnit.SECONDS))
            assertEquals(DeliveryCheckSendNowOutcome.CHECK_OFF, result)
            assertFalse(bridge.isOn)
            // The aborted press never started the upload round.
            assertEquals(0, transport.calls)
            assertEquals(0, bridge.nextUploadCalls)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test fun sendNowPressedWhileExecutorBusyAndSwitchedOffAsksTheNodeNothing() {
        val bridge = FakeSendNowBridge(validUploadKey)
        val transport = FakeSendNowTransport()
        val executor = Executors.newSingleThreadScheduledExecutor()
        try {
            val worker = sendNowWorker(bridge, transport, executor)
            // Occupy the worker's only thread, then press, then switch off: both queue behind it.
            val blockerStarted = CountDownLatch(1)
            val releaseBlocker = CountDownLatch(1)
            executor.execute {
                blockerStarted.countDown()
                releaseBlocker.await(10, TimeUnit.SECONDS)
            }
            assertTrue(blockerStarted.await(10, TimeUnit.SECONDS))
            val latch = CountDownLatch(1)
            var result: DeliveryCheckSendNowOutcome? = null
            assertTrue(worker.sendNow { outcome -> result = outcome; latch.countDown() })
            val offLatch = CountDownLatch(1)
            worker.switchOff(
                DeliveryCheck.buildSetPayload(on = false, deleteResults = false, nowMs = 50_000L, timeZone = utc),
                deleteResults = false,
            ) { offLatch.countDown() }
            releaseBlocker.countDown()
            assertTrue("send-now finished", latch.await(10, TimeUnit.SECONDS))
            assertTrue("switch-off finished", offLatch.await(10, TimeUnit.SECONDS))
            assertEquals(DeliveryCheckSendNowOutcome.CHECK_OFF, result)
            assertEquals(0, bridge.sendNowCalls)
            assertEquals(0, bridge.nextUploadCalls)
            assertEquals(0, transport.calls)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test fun sendNowRoundReportsItsRealEnd() {
        // Two waiting reports, the second PUT fails: not "Sent."
        run {
            val bridge = FakeSendNowBridge(validUploadKey).apply {
                outcome = "waiting"
                reportsWaiting = 2
            }
            val transport = FakeSendNowTransport().apply {
                putResults.addAll(listOf(true, false))
            }
            val executor = Executors.newSingleThreadScheduledExecutor()
            try {
                val result = awaitSendNow(sendNowWorker(bridge, transport, executor))
                assertEquals(DeliveryCheckSendNowOutcome.UPLOAD_FAILED, result)
                assertEquals(2, transport.calls)
            } finally {
                executor.shutdownNow()
            }
        }
        // Two waiting reports, the network goes after the first: not "Sent."
        run {
            val bridge = FakeSendNowBridge(validUploadKey).apply {
                outcome = "waiting"
                reportsWaiting = 2
                dropNetworkAfterUpload = true
            }
            val transport = FakeSendNowTransport()
            val executor = Executors.newSingleThreadScheduledExecutor()
            try {
                val result = awaitSendNow(sendNowWorker(bridge, transport, executor))
                assertEquals(DeliveryCheckSendNowOutcome.NO_NETWORK, result)
                assertEquals(1, transport.calls)
            } finally {
                executor.shutdownNow()
            }
        }
        // A pending deletion succeeds, then the PUT fails: not "Sent."
        run {
            val bridge = FakeSendNowBridge(validUploadKey).apply {
                outcome = "made"
                deletePending = true
                reportsWaiting = 1
            }
            val transport = FakeSendNowTransport().apply { ok = false }
            val executor = Executors.newSingleThreadScheduledExecutor()
            try {
                val result = awaitSendNow(sendNowWorker(bridge, transport, executor))
                assertEquals(DeliveryCheckSendNowOutcome.UPLOAD_FAILED, result)
                assertEquals(
                    listOf(DeliveryCheckMethod.DELETE, DeliveryCheckMethod.PUT),
                    transport.methods,
                )
            } finally {
                executor.shutdownNow()
            }
        }
        // A failing internet_status is "Could not send", not "No connection you allow".
        run {
            val bridge = FakeSendNowBridge(validUploadKey).apply {
                outcome = "made"
                internetReplyOk = false
            }
            val transport = FakeSendNowTransport()
            val executor = Executors.newSingleThreadScheduledExecutor()
            try {
                val result = awaitSendNow(sendNowWorker(bridge, transport, executor))
                assertEquals(DeliveryCheckSendNowOutcome.UPLOAD_FAILED, result)
                assertEquals(0, transport.calls)
            } finally {
                executor.shutdownNow()
            }
        }
    }

    @Test fun sendNowWaitingThenMadeRunsOneMoreRoundOnce() {
        // waiting -> round uploads everything -> asked again -> made -> one more round.
        run {
            val bridge = FakeSendNowBridge(validUploadKey).apply {
                outcomeScript.addAll(listOf("waiting", "made"))
                reportsWaiting = 1
            }
            val transport = FakeSendNowTransport()
            val executor = Executors.newSingleThreadScheduledExecutor()
            try {
                val result = awaitSendNow(sendNowWorker(bridge, transport, executor))
                assertEquals(DeliveryCheckSendNowOutcome.SENT, result)
                assertEquals(2, bridge.sendNowCalls)
                assertEquals(2, transport.calls)
            } finally {
                executor.shutdownNow()
            }
        }
        // waiting -> round uploads everything -> asked again -> nothing new: still Sent., no extra round.
        run {
            val bridge = FakeSendNowBridge(validUploadKey).apply {
                outcomeScript.addAll(listOf("waiting", "nothing_new"))
                reportsWaiting = 1
            }
            val transport = FakeSendNowTransport()
            val executor = Executors.newSingleThreadScheduledExecutor()
            try {
                val result = awaitSendNow(sendNowWorker(bridge, transport, executor))
                assertEquals(DeliveryCheckSendNowOutcome.SENT, result)
                assertEquals(2, bridge.sendNowCalls)
                assertEquals(1, transport.calls)
            } finally {
                executor.shutdownNow()
            }
        }
        // waiting -> round uploads everything -> asked again -> limit: LIMIT, not Sent.
        run {
            val bridge = FakeSendNowBridge(validUploadKey).apply {
                outcomeScript.addAll(listOf("waiting", "limit"))
                reportsWaiting = 1
            }
            val transport = FakeSendNowTransport()
            val executor = Executors.newSingleThreadScheduledExecutor()
            try {
                val result = awaitSendNow(sendNowWorker(bridge, transport, executor))
                assertEquals(DeliveryCheckSendNowOutcome.LIMIT, result)
                assertEquals(2, bridge.sendNowCalls)
                assertEquals(1, transport.calls)
            } finally {
                executor.shutdownNow()
            }
        }
    }

    @Test fun recreatedPageAttachesToTheRunningPressAndGetsItsResult() {
        val bridge = FakeSendNowBridge(validUploadKey).apply {
            outcome = "made"
            reportsWaiting = 1
            sendNowGate = CountDownLatch(1)
        }
        val transport = FakeSendNowTransport()
        val executor = Executors.newSingleThreadScheduledExecutor()
        try {
            val worker = sendNowWorker(bridge, transport, executor)
            val firstLatch = CountDownLatch(1)
            var first: DeliveryCheckSendNowOutcome? = null
            assertTrue(worker.sendNow { outcome -> first = outcome; firstLatch.countDown() })
            assertTrue("node reached", bridge.sendNowEntered.await(10, TimeUnit.SECONDS))
            // A recreated page attaches instead of pressing again.
            val secondLatch = CountDownLatch(1)
            var second: DeliveryCheckSendNowOutcome? = null
            assertTrue(worker.isSendNowInFlight())
            assertTrue(worker.addSendNowListener { outcome -> second = outcome; secondLatch.countDown() })
            assertFalse(worker.sendNow { })
            bridge.sendNowGate!!.countDown()
            assertTrue(firstLatch.await(10, TimeUnit.SECONDS))
            assertTrue(secondLatch.await(10, TimeUnit.SECONDS))
            assertEquals(DeliveryCheckSendNowOutcome.SENT, first)
            assertEquals(DeliveryCheckSendNowOutcome.SENT, second)
            assertEquals(1, bridge.sendNowCalls)
            assertEquals(1, transport.calls)
            // Nobody is sending now: attaching is refused and a fresh press works.
            assertFalse(worker.isSendNowInFlight())
            assertFalse(worker.addSendNowListener { })
            bridge.reportsWaiting = 1
            assertEquals(DeliveryCheckSendNowOutcome.SENT, awaitSendNow(worker))
        } finally {
            executor.shutdownNow()
        }
    }

    @Test fun sendNowTextsAreTheWordsOnThePage() {
        assertEquals("Send the results now", DeliveryCheckXmlTexts.text(DeliveryCheckMsg.SEND_NOW))
        assertEquals("Sending…", DeliveryCheckXmlTexts.text(DeliveryCheckMsg.SENDING))
        assertEquals("Sent.", DeliveryCheckXmlTexts.text(DeliveryCheckMsg.SEND_SENT))
        assertEquals("Nothing new to send.", DeliveryCheckXmlTexts.text(DeliveryCheckMsg.SEND_NOTHING_NEW))
        assertEquals("Already sent 8 times today. The rest goes tomorrow.", DeliveryCheckXmlTexts.text(DeliveryCheckMsg.SEND_LIMIT))
        assertEquals("No connection you allow for this right now. Your phone tries again by itself.", DeliveryCheckXmlTexts.text(DeliveryCheckMsg.SEND_NO_NETWORK))
        assertEquals("Could not send. Your phone tries again by itself.", DeliveryCheckXmlTexts.text(DeliveryCheckMsg.SEND_FAILED))
        assertEquals("Turn Pathweft on first.", DeliveryCheckXmlTexts.text(DeliveryCheckMsg.SEND_NOT_ON))
    }

    @Test fun switchOffAfterDeleteWaitsForDeleteRound() {
        val bridge = FakeSendNowBridge(validUploadKey).apply {
            deletePending = true
            reportsWaiting = 0
        }
        val transport = FakeSendNowTransport()
        val executor = Executors.newSingleThreadScheduledExecutor()
        try {
            val worker = sendNowWorker(bridge, transport, executor)
            val done = CountDownLatch(1)
            var methodsAtDone: List<DeliveryCheckMethod> = emptyList()
            worker.switchOff(
                DeliveryCheck.buildSetPayload(on = false, deleteResults = true, nowMs = 50_000L, timeZone = utc),
                deleteResults = true,
                afterDelete = true,
            ) {
                methodsAtDone = transport.methods.toList()
                done.countDown()
            }
            assertTrue("switch-off finished", done.await(10, TimeUnit.SECONDS))
            assertEquals(listOf(DeliveryCheckMethod.DELETE), methodsAtDone)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test fun everyDeliveryCheckTextExistsInResources() {
        assertEquals(DeliveryCheckMsg.entries.toSet(), DELIVERY_CHECK_STRINGS.keys)
        assertEquals(DeliveryCheckPlural.entries.toSet(), DELIVERY_CHECK_PLURALS.keys)
        for (msg in DeliveryCheckMsg.entries) assertTrue(msg.resource, DeliveryCheckXmlTexts.has(msg.resource))
        for (plural in DeliveryCheckPlural.entries) assertTrue(plural.resource, DeliveryCheckXmlTexts.has(plural.resource))
    }
}
