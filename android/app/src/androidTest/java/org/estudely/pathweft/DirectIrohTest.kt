package org.estudely.pathweft

import android.Manifest
import android.content.Context
import android.net.ConnectivityManager
import android.os.Build
import android.os.SystemClock
import android.util.Base64
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assume
import org.junit.Before
import org.junit.Test
import java.io.File
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress

/**
 * iroh trial (D-97) step 3: T17 and T18 on a virtual phone, against the
 * local relay the driver (`scripts/direct_trial_check.py`) starts. Without
 * the driver's `directRelay` argument the class is skipped, so a normal
 * pass stays as it is. The relay payload carries no secret: a local
 * certificate for local names only.
 */
class DirectIrohTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context: Context = instrumentation.targetContext

    private fun relayPayload(): JSONObject? {
        val encoded = InstrumentationRegistry.getArguments().getString("directRelay") ?: return null
        return JSONObject(String(Base64.decode(encoded, Base64.NO_WRAP), Charsets.UTF_8))
    }

    private fun call(operation: String, payload: JSONObject = JSONObject()): JSONObject {
        val reply = JSONObject(
            NativeBridge.call(File(context.filesDir, "pathweft").absolutePath, operation, payload.toString())
        )
        assertTrue("$operation failed: ${reply.optString("error")}", reply.optBoolean("ok"))
        return reply.getJSONObject("result")
    }

    /** The usable addresses Android itself reports, in the same sense as
     *  [DirectNetwork.usable], without zone ids. */
    private fun androidAddresses(): List<String> {
        val manager = context.getSystemService(ConnectivityManager::class.java)
        val network = manager.activeNetwork ?: return emptyList()
        val props = manager.getLinkProperties(network) ?: return emptyList()
        fun usable(address: InetAddress): Boolean {
            if (address.isLoopbackAddress || address.isLinkLocalAddress ||
                address.isAnyLocalAddress || address.isMulticastAddress) return false
            if (address is Inet6Address &&
                (address.isSiteLocalAddress || (address.address[0].toInt() and 0xFE) == 0xFC)) return false
            return true
        }
        return props.linkAddresses.map { it.address }
            .filter { usable(it) }
            .map { it.hostAddress?.substringBefore('%') ?: "" }
            .filter { it.isNotEmpty() }
    }

    @Before fun prepare() {
        Assume.assumeTrue("no directRelay argument", relayPayload() != null)
        // On Android 17 the emulator alias counts as local network [B].
        runCatching {
            instrumentation.uiAutomation.grantRuntimePermission(
                context.packageName, Manifest.permission.ACCESS_LOCAL_NETWORK
            )
        }
        Terms.agree(context)
        NodeController.initialize(context)
    }

    private fun probePair(host: String): JSONObject {
        val relay = relayPayload()!!
        assertEquals(true, call("direct_test_relay", relay).getBoolean("runner"))
        val expect = org.json.JSONArray()
        for (address in androidAddresses()) expect.put(address)
        call(
            "direct_probe",
            JSONObject()
                .put("mode", "pair")
                .put("expect", expect)
                .put("host", host)
                .put("seconds", 60)
        )
        val deadline = SystemClock.elapsedRealtime() + 150_000
        while (SystemClock.elapsedRealtime() < deadline) {
            val result = call("direct_probe_result")
            if (result.optBoolean("done")) return result
            SystemClock.sleep(2_000)
        }
        error("the probe never finished")
    }

    private fun appStillAnswers() {
        val started = JSONObject(
            NativeBridge.call(
                File(context.filesDir, "pathweft").absolutePath, "start",
                JSONObject().put("listen", "127.0.0.1:0").toString()
            )
        )
        assertTrue("start failed", started.optBoolean("ok"))
        val status = call("direct_status")
        assertTrue("direct_status has no runner flag", status.has("runner"))
        call("stop")
    }

    /** T17: through the local relay by emulator address; both sides direct,
     *  the phone's own addresses listed, no threads left. */
    @Test fun pairThroughLocalRelay() {
        val result = probePair(host = "")
        assertEquals("pathweft-direct-test-build", result.getString("build"))
        assertTrue(
            "interface listing did not give the phone's addresses",
            result.getBoolean("listed")
        )
        assertEquals("direct", result.getString("ask"))
        assertEquals("direct", result.getString("answer"))
        assertEquals(0, result.getInt("threads_left"))
        appStillAnswers()
    }

    /** T18: through adb reverse and localhost (a real name through
     *  getaddrinfo, TCP only): the name resolves and both sides measure. */
    @Test fun pairByNameWithoutUdp() {
        val result = probePair(host = "localhost")
        assertTrue("localhost did not resolve", result.getBoolean("looked_up"))
        assertTrue(
            "interface listing did not give the phone's addresses",
            result.getBoolean("listed")
        )
        assertTrue("asker did not measure: ${result.getString("ask")}",
            result.getString("ask") in setOf("direct", "relay"))
        assertTrue("answerer did not measure: ${result.getString("answer")}",
            result.getString("answer") in setOf("direct", "relay"))
        assertEquals(0, result.getInt("threads_left"))
        appStillAnswers()
    }
}

/** Mute-check helper for T21 (step 3, part B): set the mute of one personal
 *  chat through the real NodeController, from instrumentation arguments. */
class DirectMuteTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context: Context = instrumentation.targetContext

    @Test fun setChatMute() {
        val args = InstrumentationRegistry.getArguments()
        val peer = args.getString("mutePeer")
        val on = args.getString("muteOn") == "1"
        Assume.assumeTrue("no mutePeer argument", !peer.isNullOrEmpty())
        Terms.agree(context)
        NodeController.initialize(context)
        val key = ChatKey(peer!!, false)
        val latch = java.util.concurrent.CountDownLatch(1)
        var saved = false
        NodeController.setMuted(key, on) { saved = it; latch.countDown() }
        assertTrue("the mute call never answered", latch.await(20, java.util.concurrent.TimeUnit.SECONDS))
        assertTrue("the mute was not saved", saved)
        val identity = JSONObject(
            NativeBridge.call(
                File(context.filesDir, "pathweft").absolutePath, "identity", "{}"
            )
        ).getJSONObject("result")
        val owner = identity.optString("id")
        assertEquals(on, MutedChatsStore.isMuted(context, owner, key))
    }
}

/** T21 helper (step 3, part B): enable internet chat through the real
 *  NodeController path, since the debug provider has no internet op. */
class DirectInternetTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context: Context = instrumentation.targetContext

    @Test fun enableInternet() {
        Assume.assumeTrue(
            "no enableInternet argument",
            InstrumentationRegistry.getArguments().getString("enableInternet") == "1"
        )
        Terms.agree(context)
        NodeController.initialize(context)
        val dir = File(context.filesDir, "pathweft").absolutePath
        fun bridge(operation: String, payload: String = "{}"): JSONObject =
            JSONObject(NativeBridge.call(dir, operation, payload))
        val status = bridge("internet_status").getJSONObject("result")
        val revision = status.getLong("revision")
        val latch = java.util.concurrent.CountDownLatch(1)
        val reply = java.util.concurrent.atomic.AtomicReference<JSONObject>()
        NodeController.internetAsk(
            "internet_configure",
            JSONObject().put("revision", revision).put("enabled", true).put("mobile_data", true).put("custom_only", true)
        ) { reply.set(it); latch.countDown() }
        assertTrue("internet_configure never answered",
            latch.await(30, java.util.concurrent.TimeUnit.SECONDS))
        val answer = reply.get()
        assertTrue("internet_configure failed: ${answer.optString("error")}", answer.optBoolean("ok"))
        val bundle = android.os.Bundle()
        bundle.putString("internetResult", answer.optJSONObject("result")?.toString() ?: "{}")
        instrumentation.sendStatus(1, bundle)
    }
}

/** T21 diagnostic helper: report the delivery-check status counts. */
class DirectCheckTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context: Context = instrumentation.targetContext

    @Test fun checkStatus() {
        Assume.assumeTrue(
            "no checkStatus argument",
            InstrumentationRegistry.getArguments().getString("checkStatus") == "1"
        )
        Terms.agree(context)
        NodeController.initialize(context)
        val latch = java.util.concurrent.CountDownLatch(1)
        val reply = java.util.concurrent.atomic.AtomicReference<JSONObject>()
        NodeController.checkAsk("check_status") { reply.set(it); latch.countDown() }
        assertTrue("check_status never answered",
            latch.await(30, java.util.concurrent.TimeUnit.SECONDS))
        val answer = reply.get()
        val result = answer.optJSONObject("result") ?: JSONObject()
        val bundle = android.os.Bundle()
        bundle.putString("taking", (result.optJSONArray("taking_part")?.length() ?: 0).toString())
        bundle.putString("notTaking", (result.optJSONArray("not_taking_part")?.length() ?: 0).toString())
        bundle.putString("pairs", (result.optJSONArray("pairs")?.length() ?: 0).toString())
        bundle.putString("on", result.opt("on")?.toString() ?: "?")
        instrumentation.sendStatus(1, bundle)
    }
}

/** Firewall proof (step 3 part C): connect as the app's own user id, once
 *  to the local alias and once to a public address. The driver reads the
 *  iptables counters around this run: the local alias must not raise
 *  REJECT, the public address must. */
class DirectFirewallTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()

    /** Says how the attempt ended, as the system's error name only: never the address. */
    private fun connect(label: String, host: String, port: Int) {
        val failure = runCatching {
            java.net.Socket().use { socket ->
                socket.connect(java.net.InetSocketAddress(host, port), 2_000)
            }
        }.exceptionOrNull()
        val how = failure?.let {
            Regex("\\bE[A-Z]{3,}\\b").find(it.message.orEmpty())?.value ?: it.javaClass.simpleName
        } ?: "connected"
        instrumentation.sendStatus(0, android.os.Bundle().apply {
            putString("stream", "\nprobe $label: $how\n")
        })
    }

    @Test fun probeFirewall() {
        Assume.assumeTrue(
            "no firewallProbe argument",
            InstrumentationRegistry.getArguments().getString("firewallProbe") == "1"
        )
        connect("local", "10.0.2.2", 1)
        connect("ipv4", "192.0.2.1", 81)
        connect("ipv6", "2001:db8::1", 81)
    }
}
