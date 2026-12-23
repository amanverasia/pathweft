package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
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

class DeliveryCheckTest {
    private val validAppKey = "0123456789abcdef0123456789abcdef"
    private val validUploadKey = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"
    private val utc = TimeZone.getTimeZone("UTC")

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

    @Test fun settingsRowsForUnavailableOffAndOnStates() {
        val now = utcMs(2026, 12, 30, 14, 0)

        // Unavailable: no rows emitted.
        assertEquals(emptyList<SettingsItem>(), DeliveryCheck.settingsItems(DeliveryCheckStatus.UNAVAILABLE, DeliveryCheckXmlTexts, now, utc))

        // Available + off: only the toggle row, no "What is sent" link.
        val offStatus = DeliveryCheckStatus.parse(ok(JSONObject().put("available", true).put("on", false)), validAppKey)
        val offItems = DeliveryCheck.settingsItems(offStatus, DeliveryCheckXmlTexts, now, utc)
        assertEquals(1, offItems.size)
        val offRow = offItems[0] as SettingsItem.DeliveryCheckToggle
        assertEquals("Help test delivery", offRow.title)
        assertEquals(
            "For testers. Sends test messages to other testers who turned this on, and sends the results to the Pathweft team.",
            offRow.text,
        )
        assertFalse(offRow.on)

        // Available + on, not sent yet: toggle row + "What is sent" link row.
        val onNotSent = DeliveryCheckStatus.parse(
            ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD").put("tester_display", "7F3K-92QD")),
            validAppKey,
        )
        val onNotSentItems = DeliveryCheck.settingsItems(onNotSent, DeliveryCheckXmlTexts, now, utc)
        assertEquals(2, onNotSentItems.size)
        val toggleNotSent = onNotSentItems[0] as SettingsItem.DeliveryCheckToggle
        assertTrue(toggleNotSent.on)
        assertEquals("On. Test number 7F3K-92QD. Results not sent yet.", toggleNotSent.text)
        val sentLink = onNotSentItems[1] as SettingsItem.Link
        assertEquals(SettingsTarget.DELIVERY_CHECK_SENT, sentLink.target)
        assertEquals("What is sent", sentLink.title)
        assertNull(sentLink.text)

        // Available + on, last sent today at 09:14.
        val todayAt0914 = utcMs(2026, 12, 30, 9, 14)
        val onToday = DeliveryCheckStatus.parse(
            ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD").put("last_upload_ms", todayAt0914)),
            validAppKey,
        )
        val toggleToday = DeliveryCheck.settingsItems(onToday, DeliveryCheckXmlTexts, now, utc)[0] as SettingsItem.DeliveryCheckToggle
        assertEquals("On. Test number 7F3K-92QD. Results last sent today at 09:14.", toggleToday.text)

        // Available + on, last sent yesterday at 21:05.
        val yesterdayAt2105 = utcMs(2026, 12, 29, 21, 5)
        val onYesterday = DeliveryCheckStatus.parse(
            ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD").put("last_upload_ms", yesterdayAt2105)),
            validAppKey,
        )
        val toggleYesterday = DeliveryCheck.settingsItems(onYesterday, DeliveryCheckXmlTexts, now, utc)[0] as SettingsItem.DeliveryCheckToggle
        assertEquals("On. Test number 7F3K-92QD. Results last sent yesterday at 21:05.", toggleYesterday.text)

        // Available + on, last sent earlier date.
        val earlier = utcMs(2026, 12, 20, 7, 30)
        val onEarlier = DeliveryCheckStatus.parse(
            ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD").put("last_upload_ms", earlier)),
            validAppKey,
        )
        val toggleEarlier = DeliveryCheck.settingsItems(onEarlier, DeliveryCheckXmlTexts, now, utc)[0] as SettingsItem.DeliveryCheckToggle
        assertEquals("On. Test number 7F3K-92QD. Results last sent 20 Dec at 07:30.", toggleEarlier.text)
    }

    @Test fun settingsModelPlacesDeliveryCheckBelowChangeKeysAndBeforeInternet() {
        val defaults = JSONObject("""{"name":"Android","listen":"0.0.0.0:0","relay":true,"contacts":[],"routes":[]}""")
        val onStatus = DeliveryCheckStatus.parse(
            ok(JSONObject().put("available", true).put("on", true).put("tester", "7F3K92QD")),
            validAppKey,
        )
        val screen = SettingsModel.build(
            SettingsInput(
                running = true,
                settings = defaults,
                version = "0.3.15",
                deliveryCheck = onStatus,
                deliveryCheckTexts = DeliveryCheckXmlTexts,
            ),
            SettingsXmlTexts,
        )
        val titles = screen.items.mapNotNull {
            when (it) {
                is SettingsItem.Toggle -> it.title
                is SettingsItem.DeliveryCheckToggle -> it.title
                is SettingsItem.InternetToggle -> it.title
                is SettingsItem.Link -> it.title
                else -> null
            }
        }
        val changeKeysIdx = titles.indexOf("Change keys as you write")
        assertEquals("Help test delivery", titles[changeKeysIdx + 1])
        assertEquals("What is sent", titles[changeKeysIdx + 2])
        assertEquals("Internet chat", titles[changeKeysIdx + 3])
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
        for (reason in listOf("no_network", "blocked", "captive", "not_validated", "suspended", "roaming", "cellular", "metered")) {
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
            fallbackApp = "0.3.15",
            fallbackPhone = "fallback",
            fallbackAndroid = "17",
            nowMs = now,
            timeZone = utc,
            texts = DeliveryCheckXmlTexts,
        )
        assertEquals("Test number 7F3K-92QD · Pathweft 0.3.15 · motorola moto g52 · Android 17", view.header)
        assertTrue(view.sentParagraph, "Sent 4 test messages yesterday." in view.sentParagraph)
        assertTrue(view.sentParagraph, "3 arrived: 2 by Bluetooth or Wi-Fi (median 5 s), 1 by internet relay (median 21 s)." in view.sentParagraph)
        assertTrue(view.sentParagraph, "1 did not arrive within 24 h (no path found)." in view.sentParagraph)
        assertEquals("Received 2 test messages.", view.receivedParagraph)
        assertTrue(view.participantsParagraph, "Taking part with: Bea, Chen (names as on this phone, never sent)." in view.participantsParagraph)
        assertTrue(view.participantsParagraph, "Not taking part: id_eli_12345… (has not turned it on, or has an older version)." in view.participantsParagraph)

        // Missing fields in last_report do not throw and still produce readable text.
        val sparseStatus = DeliveryCheckStatus.parse(
            ok(JSONObject().put("available", true).put("on", true).put("last_report", JSONObject().put("sent", JSONArray().put(JSONObject())))),
            validAppKey,
        )
        val sparseView = DeliveryCheckFormat.formatReport(
            status = sparseStatus,
            contactNamesById = emptyMap(),
            fallbackApp = "0.3.15",
            fallbackPhone = "Pixel 9a",
            fallbackAndroid = "17",
            nowMs = now,
            timeZone = utc,
            texts = DeliveryCheckXmlTexts,
        )
        assertTrue(sparseView.header, "Pathweft 0.3.15" in sparseView.header)
        assertTrue(sparseView.sentParagraph.isNotEmpty())
        assertEquals("Received no test messages.", sparseView.receivedParagraph)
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

    @Test fun everyDeliveryCheckTextExistsInResources() {
        assertEquals(DeliveryCheckMsg.entries.toSet(), DELIVERY_CHECK_STRINGS.keys)
        assertEquals(DeliveryCheckPlural.entries.toSet(), DELIVERY_CHECK_PLURALS.keys)
        for (msg in DeliveryCheckMsg.entries) assertTrue(msg.resource, DeliveryCheckXmlTexts.has(msg.resource))
        for (plural in DeliveryCheckPlural.entries) assertTrue(plural.resource, DeliveryCheckXmlTexts.has(plural.resource))
    }
}
