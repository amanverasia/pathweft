package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Before
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.util.Locale
import java.util.TimeZone
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeoutException
import java.util.concurrent.TimeUnit
import javax.xml.parsers.DocumentBuilderFactory

/** The actual texts of `res/values/direct_check.xml`, for JVM tests. */
internal object DirectXmlTexts : DirectTexts {
    private val values = HashMap<String, String>()
    private val plurals = HashMap<String, Map<String, String>>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/res/values/direct_check.xml")).documentElement
        for (i in 0 until root.childNodes.length) {
            val node = root.childNodes.item(i) as? Element ?: continue
            val name = node.getAttribute("name")
            when (node.tagName) {
                "string" -> values[name] = node.textContent
                "plurals" -> plurals[name] = (0 until node.childNodes.length)
                    .mapNotNull { node.childNodes.item(it) as? Element }
                    .associate { it.getAttribute("quantity") to it.textContent }
            }
        }
    }

    private fun name(type: Class<*>, id: Int): String = type.fields.first { it.getInt(null) == id }.name

    override fun text(id: Int, vararg args: Any): String =
        String.format(Locale.ENGLISH, values.getValue(name(R.string::class.java, id)), *args)

    override fun plural(id: Int, count: Int, vararg args: Any): String = String.format(
        Locale.ENGLISH,
        plurals.getValue(name(R.plurals::class.java, id)).getValue(if (count == 1) "one" else "other"),
        *args,
    )
}

private class CountingDirectBridge : DirectBridge {
    val calls = java.util.Collections.synchronizedList(mutableListOf<String>())
    var reply: JSONObject = JSONObject().put("ok", true).put(
        "result", JSONObject().put("available", true).put("on", true).put("state", "ready"),
    )

    override fun isRunning() = true
    override fun status() = reply.also { calls += "status" }
    override fun set(on: Boolean) = reply.also { calls += "set $on" }
    override fun testNow(): JSONObject {
        calls += "test"
        return JSONObject().put("ok", true).put("result", JSONObject().put("outcome", "limit"))
    }
}

private const val QUESTION_DELIVERY =
    "Your phone sends the Pathweft team the results once a day, or when you tap “Send the results now”: " +
    "when each test message was due, left and arrived, a running number for each test message, which way " +
    "it went, how often it was tried and why it failed, whether you sent it with the button, and the test" +
    " numbers of both phones. Also your phone model, Android version, app version and time zone, when " +
    "Pathweft started, and when internet chat could or could not use your connection, and why. Never your" +
    " messages, names or keys. The results are encrypted so that only the team can read them. Cloudflare " +
    "stores them for us and sees your IP address. We keep them for 90 days."
private const val PRIVACY_APP =
    "In test versions (internal and closed testing, and the app file on GitHub), testing data is required and turns on after you agree in the “Before you start” screen. " +
    "Once a day, when an urgent event occurs, or when you tap Send the results now, your phone sends sealed technical " +
    "diagnostics to the team under a random test number: device info (brand, manufacturer, Android API and patch level, " +
    "whether Play Services and Bluetooth/Direct Wi-Fi features are present), app health (standby bucket, battery setting, " +
    "power-save state, RAM, app data size, free storage bucket, permission and switch states, onboarding milestones, and " +
    "deltas for Doze entries, uptime, boot restores/refusals, CPU time and app network bytes), radio and relay counters, " +
    "scrubbed crash and process-exit records (class name and Pathweft/Android stack frames only — never exception message " +
    "text), problem marks from the 5 fixed buttons you tap, and aggregate test and message delivery counts (including " +
    "test-message paths, timings, failure reasons and both phones’ test numbers). For this your phone also sends short " +
    "test messages by itself to the phones of contacts who have testing data on, the same ways your messages go. Never your messages, chat or group names, " +
    "contact or group IDs, keys, invites, custom relay URLs, Wi-Fi names, Bluetooth addresses, phone numbers, e-mail " +
    "addresses, or location. Reports are encrypted so only the team can read them. Cloudflare delivers them for us; our " +
    "Worker does not store your IP address. We keep reports for 90 days. You can remove your sent results and withdraw " +
    "consent at any time in Settings → Testing data (required) → “Delete my sent results &amp; close”, which requests " +
    "deletion, turns testing data off, stops Pathweft, and closes the app. This testing pipeline is removed before the " +
    "public beta."
private const val PRIVACY_APP_DIRECT =
    "“Test direct connections” (iroh) is also on after you agree, and you can turn it off in Settings. While it is on, the results say " +
    "when each test ran, which phone started it, and whether by itself or with Test now, a random number for each test, " +
    "the test numbers of both phones, whether it worked and how long it took, whether you were on Wi-Fi or mobile data " +
    "and whether Android counts the Wi-Fi as limited (metered), your mobile operator, which kinds of internet address " +
    "(IPv4 or IPv6) your phone had and used, and whether both phones were on the same network, never your IP address."
private const val PRIVACY_DIRECT =
    "“Test direct connections” is on after you agree, and you can turn it off in Settings. If you turned it off in an earlier " +
    "version, it stays off. While it is on, your phone connects now and " +
    "then to the phones of contacts who have it on too. Those phones see " +
    "all your phone’s IP addresses, including those of your home network, mobile data, hotspot or VPN. " +
    "An IP address can show your internet provider and roughly where you are. " +
    "A relay server run by the company number 0 helps the phones find " +
    "each other. It sees your IP address, when you connect, how much is sent and which two phones are " +
    "connected, under keys made new for each test. It cannot read what is sent. Only test data goes this " +
    "way, never your messages. It uses an estimated 1 MB of data a day by itself with 5 contacts taking part, " +
    "more if you tap Test now often, and at most about 15 MB a day at the limit of 150 tests a day. " +
    "It also uses mobile data, but never while roaming. This test ends before the public beta."

class DirectCheckTest {
    /** Both values of the constant and both sides of API 31 are set here, never taken from the build. */
    @Before fun shownOnANewPhone() {
        DirectTrial.shownForTest = true
        DirectTrial.apiForTest = 31
    }

    private val texts = DirectXmlTexts
    private val zone = TimeZone.getTimeZone("UTC")
    /** 26 December 2026, 18:20 UTC. */
    private val now = 1_798_309_200_000L
    private val names = mapOf("b" to "Bea", "d" to "Dev")

    @After fun putBack() {
        DirectTrial.shownForTest = null
        DirectTrial.apiForTest = null
        DirectCheck.bridgeForTest = null
    }

    private fun status(
        on: Boolean = true,
        state: String = "ready",
        reason: String? = null,
        takingPart: List<String> = listOf("b", "d"),
        run: DirectRun? = null,
        next: List<String> = emptyList(),
        last: DirectLast? = null,
        summary: DirectSummary? = null,
    ) = DirectStatus(true, on, state, reason, takingPart, run, next, last, summary)

    private fun last(
        result: String,
        answering: Boolean = false,
        connectMs: Long? = 600,
        directMs: Long? = null,
        droppedBack: Boolean = false,
        readyMs: Long? = 3_000,
    ) = DirectLast("b", answering, result, now - 60_000, readyMs, connectMs, directMs, 118, 46, droppedBack)

    private fun page(status: DirectStatus, testing: Boolean = false) =
        DirectModel.page(status, { names[it] ?: it }, now, zone, texts, testing)

    private fun row(status: DirectStatus) = DirectModel.rowText(status, texts) { "today at 18:20" }

    private fun lines(card: DirectCard) = card.steps.map { listOf(it.text, it.time, it.state.name) }

    @Test fun rowSaysEveryState() {
        assertEquals(
            "For testers. Tries whether your phone and a contact’s phone can connect directly over the internet. " +
                "That contact’s phone and a relay of the company number 0 see your phone’s IP addresses.",
            row(status(on = false, state = "off")),
        )
        assertEquals("On. No test yet.", row(status()))
        assertEquals("On. Last test today at 18:20: direct.", row(status(last = last("direct"))))
        assertEquals("On. Last test today at 18:20: through a relay.", row(status(last = last("relay"))))
        for (other in listOf("unconfirmed", "no_connection", "no_answer", "slept", "network_changed", "relay_down",
            "declined", "stopped", "error", "nobody_connected")) {
            assertEquals(other, "On. Last test today at 18:20: did not work.", row(status(last = last(other))))
        }
        fun waiting(reason: String) = row(status(state = "waiting", reason = reason, last = last("direct")))
        assertEquals("On. Waiting: needs Internet.", waiting("internet_chat"))
        assertEquals("On. Paused while a VPN is on.", waiting("vpn"))
        for (reason in listOf("roaming", "captive", "not_validated", "no_facts", "delivery_off")) {
            assertEquals(reason, "On. Waiting for a connection you allow.", waiting(reason))
        }
    }

    @Test fun rowIsOnlyUnderTheFirstSwitchWhileThatIsOn() {
        val on = DeliveryCheckStatus(available = true, on = true)
        fun items(delivery: DeliveryCheckStatus, direct: DirectStatus) = DirectCheck.settingsItems(
            delivery, direct, texts, DeliveryCheckXmlTexts, now, zone,
        )
        assertEquals(1, items(on, status(on = false, state = "off")).size)
        assertEquals("Test direct connections", (items(on, status())[0] as SettingsItem.DirectToggle).title)
        assertTrue(items(on.copy(on = false), status()).isEmpty())
        assertTrue(items(DeliveryCheckStatus.UNAVAILABLE, status()).isEmpty())
        assertTrue(items(on, DirectStatus.UNAVAILABLE).isEmpty())
        // Stopped after errors: not available, but still on, so it can be turned off.
        assertEquals(1, items(on, status().copy(available = false, state = "error_disabled")).size)
        DirectTrial.shownForTest = false
        assertTrue(items(on, status()).isEmpty())
        DirectTrial.shownForTest = true
        assertEquals(1, items(on, status()).size)
    }

    /**
     * The first switch is answered on the node's only worker, and the trial's status is asked of
     * that same worker and waited for. Asked from inside the first answer it would never come.
     */
    @Test fun settingsReadsBothWithoutBlockingTheWorker() {
        val worker = Executors.newSingleThreadExecutor()
        DirectCheck.bridgeForTest = object : DirectBridge {
            override fun isRunning() = true
            override fun status(): JSONObject = try {
                worker.submit<JSONObject> { CountingDirectBridge().reply }.get(2, TimeUnit.SECONDS)
            } catch (_: TimeoutException) {
                JSONObject().put("ok", false)
            }
            override fun set(on: Boolean) = status()
            override fun testNow() = status()
        }
        val done = CountDownLatch(1)
        var read: DirectStatus? = null
        DirectCheck.readBoth(
            OwnerChanges(), { answer -> worker.execute { answer(DeliveryCheckStatus(available = true, on = true)) } },
        ) { _, direct, _ ->
            read = direct
            done.countDown()
        }
        assertTrue(done.await(5, TimeUnit.SECONDS))
        assertTrue("the trial's status never came", read!!.on)
        worker.shutdownNow()
    }

    @Test fun anAnswerFromBeforeTheOwnersChangeIsDropped() {
        DirectCheck.bridgeForTest = CountingDirectBridge()
        val changes = OwnerChanges()
        fun read(meanwhile: () -> Unit): Boolean {
            var answer: ((DeliveryCheckStatus) -> Unit)? = null
            val done = CountDownLatch(1)
            var dropped = false
            DirectCheck.readBoth(changes, { answer = it }) { _, _, outdated ->
                dropped = outdated()
                done.countDown()
            }
            meanwhile()
            answer!!(DeliveryCheckStatus(available = true, on = true))
            assertTrue(done.await(5, TimeUnit.SECONDS))
            return dropped
        }
        assertFalse(read {})
        assertTrue("turned off while the answer was on its way", read { changes.changed() })
        assertFalse("the next read counts again", read {})
    }

    @Test fun nothingBelowApi31() {
        DirectTrial.apiForTest = 30
        assertFalse(DirectTrial.shown)
        assertTrue(
            DirectCheck.settingsItems(
                DeliveryCheckStatus(available = true, on = true), status(), texts, DeliveryCheckXmlTexts, now, zone,
            ).isEmpty(),
        )
    }

    @Test fun turningOffALeftOnTrialIsAskedAgain() {
        DirectTrial.shownForTest = false
        val asked = CountDownLatch(3)
        DirectCheck.bridgeForTest = object : DirectBridge {
            override fun isRunning() = true
            override fun status() = JSONObject()
            override fun set(on: Boolean): JSONObject {
                asked.countDown()
                return JSONObject().put("ok", asked.count == 0L)
            }
            override fun testNow() = JSONObject()
        }
        DirectCheck.serviceStarted(waitMs = 1)
        assertTrue(asked.await(5, TimeUnit.SECONDS))
    }

    private fun settled() {
        val latch = CountDownLatch(1)
        DeliveryCheck.runOnIo { latch.countDown() }
        assertTrue(latch.await(5, TimeUnit.SECONDS))
    }

    @Test fun shownAsksTheCore() {
        val bridge = CountingDirectBridge().also { DirectCheck.bridgeForTest = it }
        assertTrue(DirectCheck.statusNow().on)
        DirectCheck.set(true) {}
        var outcome = ""
        DirectCheck.testNow { outcome = it }
        DirectCheck.serviceStarted()
        settled()
        assertEquals(listOf("status", "set true", "test"), bridge.calls.toList())
        assertEquals("limit", outcome)
    }

    @Test fun hiddenAsksNothingButToTurnOff() {
        val bridge = CountingDirectBridge().also { DirectCheck.bridgeForTest = it }
        DirectTrial.shownForTest = false
        assertEquals(DirectStatus.UNAVAILABLE, DirectCheck.statusNow())
        var answered: DirectStatus? = null
        DirectCheck.set(true) { answered = it }
        DirectCheck.testNow {}
        DirectCheck.serviceStarted(waitMs = 1)
        settled()
        val until = System.currentTimeMillis() + 5_000
        while (bridge.calls.isEmpty() && System.currentTimeMillis() < until) Thread.sleep(5)
        assertEquals(DirectStatus.UNAVAILABLE, answered)
        assertEquals(listOf("set false"), bridge.calls.toList())
    }

    @Test fun parsesTheCoreReply() {
        val reply = JSONObject().put("ok", true).put(
            "result",
            JSONObject().put("available", true).put("on", true).put("state", "running").put("reason", JSONObject.NULL)
                .put("taking_part", JSONArray().put("b"))
                .put("next", JSONArray().put("d"))
                .put(
                    "run",
                    JSONObject().put("peer", "b").put("role", "answer").put("stage", "trying")
                        .put("stage_since_ms", 5).put("ready_ms", 3000).put("connect_ms", JSONObject.NULL),
                )
                .put("last", JSONObject.NULL)
                .put(
                    "summary",
                    JSONObject().put("day", "2026-12-25").put("total", 6).put("direct", 4)
                        .put("direct_median_ms", 2000).put("relay", 1).put("failed", 0)
                        .put("not_counted", 1).put("no_answer", 1),
                ),
        )
        val parsed = DirectStatus.parse(reply)
        assertNull(parsed.reason)
        assertTrue(parsed.running)
        assertEquals(DirectRun("b", true, "trying", 5, 3000, null), parsed.run)
        assertNull(parsed.last)
        assertEquals(setOf("b", "d"), parsed.contactIds())
        // The design's own sentence.
        assertEquals(
            "6 tests yesterday. 4 direct (median 2 s), 1 through a relay, 1 not counted (the other phone did not answer).",
            DirectModel.summary(parsed.summary!!, now, zone, texts),
        )
        assertEquals(DirectStatus.UNAVAILABLE, DirectStatus.parse(JSONObject().put("ok", false)))
        assertEquals(DirectStatus.UNAVAILABLE, DirectStatus.parse(null))
    }

    @Test fun summaryInOtherShapes() {
        val one = DirectSummary("2026-12-26", 1, 0, null, 0, 1, 0, 0)
        assertEquals("1 test today. 1 did not work.", DirectModel.summary(one, now, zone, texts))
        val mixed = DirectSummary("2026-12-20", 3, 1, 640, 0, 0, 2, 1)
        assertEquals(
            "3 tests on 20 Dec. 1 direct (median 0.6 s), 2 not counted.",
            DirectModel.summary(mixed, now, zone, texts),
        )
    }

    @Test fun theDayWordFollowsTheCore() {
        fun word(age: Long) = DirectModel.summary(DirectSummary("2026-12-20", 1, 0, null, 1, 0, 0, 0, age), now, zone, texts)
        assertEquals("1 test today. 1 through a relay.", word(0))
        assertEquals("1 test yesterday. 1 through a relay.", word(1))
        assertEquals("1 test on 20 Dec. 1 through a relay.", word(6))
    }

    @Test fun runningStepsFollowTheStage() {
        fun running(stage: String, answering: Boolean = false) = page(
            status(
                state = "running",
                run = DirectRun("b", answering, stage, now - 9_000, 3_000, 600),
                next = listOf("d"),
            ),
        )
        val asking = running("asking")
        assertEquals("Testing with Bea…", asking.card!!.title)
        assertEquals(
            listOf(
                listOf("Starting with Bea’s phone", "9 s…", "NOW"),
                listOf("Finding each other through the relay", "", "NEXT"),
                listOf("Try directly", "", "NEXT"),
                listOf("Result", "", "NEXT"),
            ),
            lines(asking.card!!),
        )
        assertEquals("Then: Dev", asking.then)
        assertFalse(asking.buttonEnabled)
        assertEquals("Getting ready for Bea’s test", running("asking", answering = true).card!!.steps[0].text)
        assertEquals(
            listOf(
                listOf("Bea’s phone is ready", "3 s", "DONE"),
                listOf("Finding each other through the relay", "9 s…", "NOW"),
                listOf("Try directly", "", "NEXT"),
                listOf("Result", "", "NEXT"),
            ),
            lines(running("connecting").card!!),
        )
        for (stage in listOf("trying", "direct_now")) {
            assertEquals(
                listOf(
                    listOf("Bea’s phone is ready", "3 s", "DONE"),
                    listOf("Found each other through the relay", "0.6 s", "DONE"),
                    listOf("Trying directly, up to 30 s", "9 s…", "NOW"),
                    listOf("Result", "", "NEXT"),
                ),
                lines(running(stage).card!!),
            )
        }
    }

    @Test fun finishedResults() {
        val direct = page(status(last = last("direct", directMs = 2_100)))
        assertEquals("Bea: direct", direct.card!!.title)
        assertEquals(
            listOf(
                listOf("Bea’s phone was ready", "3 s", "DONE"),
                listOf("Found each other through the relay", "0.6 s", "DONE"),
                listOf("Direct, and still direct after 30 s", "2.1 s", "DONE"),
                listOf("Result", "Direct", "DONE"),
            ),
            lines(direct.card!!),
        )
        assertEquals("There and back: 46 ms direct, 118 ms through the relay.", direct.detail)
        assertTrue(direct.buttonEnabled)

        val relay = page(status(last = last("relay")))
        assertEquals("Bea: through a relay", relay.card!!.title)
        assertEquals(listOf("No direct way within 30 s", "30 s", "FAILED"), lines(relay.card!!)[2])
        assertEquals("This is a useful result too. There and back: 118 ms.", relay.detail)

        val dropped = page(status(last = last("relay", directMs = 900, droppedBack = true)))
        assertEquals("Was direct for a moment, then through the relay.", dropped.card!!.steps[2].text)
        val slept = page(status(last = last("slept", directMs = 900, droppedBack = true)))
        assertEquals("A phone went to sleep.", slept.card!!.steps[2].text)
        // This phone saw a direct way, the other did not: no claim that there was none.
        val oneSided = page(status(last = last("relay", directMs = 900)))
        assertEquals(
            listOf("Bea’s phone was ready", "Found each other through the relay", "Result"),
            oneSided.card!!.steps.map { it.text },
        )

        fun failed(result: String, answering: Boolean = false) =
            page(status(last = last(result, answering, connectMs = null, readyMs = if (result == "no_answer") null else 3_000)))
        assertEquals(
            listOf(listOf("Not started. Bea isn’t reachable right now, has an older version, or turned direct tests off.", "", "FAILED"), listOf("Result", "Did not work", "FAILED")),
            lines(failed("no_answer").card!!),
        )
        for ((result, line) in listOf(
            "slept" to "A phone went to sleep.",
            "network_changed" to "The network changed.",
            "relay_down" to "The relay did not answer.",
        )) {
            val card = failed(result).card!!
            assertEquals("Bea: did not work", card.title)
            assertEquals(listOf("Bea’s phone was ready", line, "Result"), card.steps.map { it.text })
        }
        assertEquals("Bea’s phone could not take part just now.", failed("declined").card!!.steps[1].text)
        assertEquals("The test was stopped.", failed("stopped").card!!.steps[1].text)
        for (result in listOf("unconfirmed", "no_connection", "error", "declined", "stopped", "nobody_connected")) {
            val card = failed(result).card!!
            assertEquals(result, "Did not work", card.steps.last().time)
            assertNull(failed(result).detail)
        }
        assertEquals("Getting ready for Bea’s test", failed("nobody_connected", answering = true).card!!.steps[0].text)
        // An old result is not drawn again.
        val old = status(last = last("direct").copy(atMs = now - DirectModel.CARD_MS - 1))
        assertNull(page(old).card)
        assertNull(page(old).detail)
    }

    @Test fun stoppedAfterErrorsAndAFailedTurnOn() {
        val words = "Stopped after errors. Turn Pathweft off and on again."
        for (on in listOf(true, false)) {
            val stopped = status(on = on, state = "error_disabled", last = last("error")).copy(available = false)
            assertEquals(words, row(stopped))
            assertEquals(words, page(stopped).feedback)
            assertFalse(page(stopped).buttonEnabled)
        }
        val delivery = DeliveryCheckStatus(available = true, on = true)
        val off = status(on = false, state = "off")
        val item = DirectCheck.settingsItems(delivery, off, texts, DeliveryCheckXmlTexts, now, zone, true)[0]
        assertEquals("Could not turn this on. Try again.", (item as SettingsItem.DirectToggle).text)
    }

    /**
     * The texts as they name what is sent (see the lists in the Rust tests
     * `every_sent_field_has_been_named`). Changing them needs the owner's yes.
     */
    @Test fun theTextsNameWhatIsSent() {
        fun xml(file: String, name: String): String {
            val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
                .parse(File("src/main/res/values/$file")).documentElement
            val strings = root.getElementsByTagName("string")
            return (0 until strings.length).map { strings.item(it) as Element }
                .first { it.getAttribute("name") == name }.textContent
        }
        assertEquals(
            QUESTION_DELIVERY,
            xml("delivery_check.xml", "delivery_check_on_p2"),
        )
        for (path in listOf("src/main/assets/privacy.html", "../../website/privacy.html")) {
            val page = File(path).readText()
            assertTrue("$path: $PRIVACY_APP", page.contains(PRIVACY_APP))
            // A release with the trial hidden leaves the direct texts out of both pages.
            if (DirectTrial.SHOWN) {
                for (paragraph in listOf("$PRIVACY_APP $PRIVACY_APP_DIRECT", PRIVACY_DIRECT)) {
                    assertTrue("$path: $paragraph", page.contains(paragraph))
                }
            } else {
                assertFalse("$path describes a switch nobody can find", page.contains("Test direct connections"))
            }
        }
    }

    @Test fun eachLimitGivesItsReason() {
        fun limited(kind: String, seconds: Int = 0, vararg peers: String) =
            page(status().copy(limit = DirectLimit(kind, peers.toList(), seconds)))
        val gap = limited("gap", 40, "b")
        assertEquals("You can test with Bea again in 40 seconds.", gap.feedback)
        assertFalse(gap.buttonEnabled)
        assertEquals("You can test with Bea again in 1 second.", limited("gap", 1, "b").feedback)
        val pair = limited("pair_day", 0, "b")
        assertEquals("That’s all for today with Bea. You can go on tomorrow.", pair.feedback)
        assertFalse(pair.buttonEnabled)
        val phone = limited("phone_day")
        assertEquals("That’s all the tests this phone can do today.", phone.feedback)
        assertFalse(phone.buttonEnabled)
        val words = "Bea’s phone isn’t taking tests right now. Try again in 150 seconds."
        // Only contact: the button is off for as long as the line says.
        val held = limited("peer", 150, "b")
        assertEquals(words, held.feedback)
        assertFalse(held.buttonEnabled)
        // Others can still be tested: the line stays, the button is on.
        val refused = status().copy(refusedBy = "b", refusedSeconds = 150)
        assertEquals(words, page(refused).feedback)
        assertTrue(page(refused).buttonEnabled)
        assertEquals(
            "That’s all for today with Bea. You can go on tomorrow.",
            page(refused.copy(limit = DirectLimit("pair_day", listOf("b")))).feedback,
        )
    }

    @Test fun limitIsReadFromTheStatus() {
        val reply = JSONObject().put("ok", true).put(
            "result",
            JSONObject().put("limit", JSONObject().put("kind", "gap").put("peers", JSONArray().put("b")).put("seconds", 40))
                .put("refused_by", "d").put("refused_seconds", 90),
        )
        val read = DirectStatus.parse(reply)
        assertEquals(DirectLimit("gap", listOf("b"), 40), read.limit)
        assertEquals("d", read.refusedBy)
        assertEquals(90, read.refusedSeconds)
        assertTrue(read.contactIds().containsAll(listOf("b", "d")))
        val none = DirectStatus.parse(JSONObject().put("ok", true).put(
            "result", JSONObject().put("limit", JSONObject.NULL).put("refused_by", JSONObject.NULL),
        ))
        assertNull(none.limit)
        assertNull(none.refusedBy)
    }

    @Test fun nobodyLimitAndWaiting() {
        val nobody = page(status(takingPart = emptyList()))
        assertEquals("Getting ready. It starts by itself with contacts whose phone has this on.", nobody.taking)
        assertFalse(nobody.buttonEnabled)
        assertEquals("Taking part: Bea, Dev (names as on this phone, never sent).", page(status()).taking)
        assertNull(page(status()).feedback)
        assertNull(page(status()).summary)
        val waiting = page(status(state = "waiting", reason = "vpn"))
        assertEquals("On. Paused while a VPN is on.", waiting.feedback)
        assertFalse(waiting.buttonEnabled)
        assertFalse(page(status(), testing = true).buttonEnabled)
        assertNotNull(page(status(last = last("direct"))).card)
    }
}
