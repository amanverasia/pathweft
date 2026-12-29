package org.estudely.pathweft.client

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class PathweftClientTest {
    @Test fun statusParsesEveryStateWithVersionFeaturesAndUnknowns() {
        val answers = ArrayDeque(listOf(FakeJson.status("none"), FakeJson.status("pending"), FakeJson.status("approved")))
        val transport = FakeTransport { _, _ -> answers.removeFirst() }
        val client = fakeClient(transport)

        val none = client.accessStatus().okValue()
        assertEquals(AccessStatus.NONE, none.status)
        assertEquals(1, none.protocolVersion)
        assertEquals("preview", none.protocolStatus)
        assertTrue(none.isSupportedProtocol)
        assertTrue(none.supports("groups"))
        assertFalse(none.supports("wake"))

        assertEquals(AccessStatus.PENDING, client.accessStatus().okValue().status)
        assertEquals(AccessStatus.APPROVED, client.accessStatus().okValue().status)
        assertEquals(listOf("access_status", "access_status", "access_status"), transport.methods())
    }

    @Test fun olderNodeStatusHasNoProtocolFieldsAndIsNotUsable() {
        val transport = FakeTransport { method, _ ->
            when (method) {
                "access_status" -> FakeJson.ok(JSONObject().put("status", "approved"))
                else -> error("unexpected $method")
            }
        }
        val client = fakeClient(transport)
        val info = client.accessStatus().okValue()
        assertNull(info.protocolVersion)
        assertFalse(info.isSupportedProtocol)
        assertEquals(PathweftError.Kind.TOO_OLD, client.send(FakeJson.alice, "hi").errKind())
        assertEquals(listOf("access_status"), transport.methods())
    }

    @Test fun futureProtocolVersionIsRefusedAsTooOldForOperations() {
        val transport = FakeTransport { method, _ ->
            when (method) {
                "access_status" -> FakeJson.status(version = 2)
                else -> error("unexpected $method")
            }
        }
        assertEquals(PathweftError.Kind.TOO_OLD, fakeClient(transport).inbox().errKind())
    }

    @Test fun missingFeatureRefusesBeforeCallingTheOperation() {
        val transport = FakeTransport { method, _ ->
            when (method) {
                "access_status" -> FakeJson.status(features = FakeJson.allFeatures - "queue")
                else -> error("unexpected $method")
            }
        }
        val client = fakeClient(transport)
        assertEquals(PathweftError.Kind.FEATURE_UNAVAILABLE, client.outbox().errKind())
        assertFalse("send" in transport.methods())
    }

    @Test fun providerInfoDistinguishesTrustedMissingAndImpostor() {
        val handler: (String, Map<String, Any>) -> String? = { _, _ -> FakeJson.status() }
        assertTrue(fakeClient(FakeTransport(handler)).providerInfo().isOk)

        val missing = PathweftProviderVerifier {
            ProviderCheck.Rejected(PathweftError(PathweftError.Kind.NOT_INSTALLED, "Pathweft is not installed on this phone"))
        }
        val missingTransport = FakeTransport(handler)
        assertEquals(PathweftError.Kind.NOT_INSTALLED, fakeClient(missingTransport, missing).providerInfo().errKind())
        assertEquals(PathweftError.Kind.NOT_INSTALLED, fakeClient(missingTransport, missing).accessStatus().errKind())
        assertTrue(missingTransport.calls.isEmpty())

        val impostor = PathweftProviderVerifier {
            ProviderCheck.Rejected(
                PathweftError(PathweftError.Kind.INVALID_PROVIDER, "The app named com.pathweft.app is not the real Pathweft (wrong signing certificate)"),
            )
        }
        val impostorTransport = FakeTransport(handler)
        assertEquals(PathweftError.Kind.INVALID_PROVIDER, fakeClient(impostorTransport, impostor).send(FakeJson.alice, "hi").errKind())
        assertTrue(impostorTransport.calls.isEmpty())
    }

    @Test fun mainThreadCallsAreRefused() {
        val transport = FakeTransport { _, _ -> FakeJson.status() }
        val client = fakeClient(transport, isMainThread = { true })
        for (call in listOf<() -> Any?>({ client.accessStatus() }, { client.send(FakeJson.alice, "hi") }, { client.providerInfo() })) {
            try {
                call()
                fail("expected main-thread refusal")
            } catch (expected: IllegalStateException) {
                assertTrue(expected.message!!.contains("main thread"))
            }
        }
        assertTrue(transport.calls.isEmpty())
    }

    @Test fun callAsyncDeliversTheResultOffTheCallingThread() {
        val transport = FakeTransport { method, _ ->
            if (method == "access_status") FakeJson.status() else FakeJson.ok(JSONObject().put("contacts", JSONArray(listOf(FakeJson.alice))))
        }
        val client = fakeClient(transport)
        var delivered: PathweftResult<List<String>>? = null
        client.callAsync<List<String>>({ runnable -> runnable.run() }, { result -> delivered = result }) { client.contacts() }
        assertEquals(listOf(FakeJson.alice), delivered!!.okValue())
    }

    @Test fun localValidationRefusesWithoutCallingTheProvider() {
        val transport = FakeTransport { _, _ -> FakeJson.status() }
        val client = fakeClient(transport)

        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.send("short-id", "hi").errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.send(FakeJson.alice, "").errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.send(FakeJson.alice, "é".repeat(257)).errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.queue(FakeJson.alice, "hi", lifetimeMs = 999).errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.queue(FakeJson.alice, "hi", lifetimeMs = 604_800_001).errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.queue(FakeJson.alice, "hi", hops = 0).errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.queue(FakeJson.alice, "hi", hops = 9).errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.inboxRead("not-a-uuid").errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.inboxRead(FakeJson.msgUuid, "short").errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.outboxForget("not-a-uuid").errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.groupSend(FakeJson.group, "a\u0000b").errKind())
        assertEquals(PathweftError.Kind.INVALID_REQUEST, client.groupStatus(start = -1).errKind())
        assertTrue("invalid local inputs must not reach the provider", transport.calls.isEmpty())
    }

    @Test fun sendParsesReceiptAndUnknownFields() {
        val transport = FakeTransport { method, fields ->
            when (method) {
                "access_status" -> FakeJson.status()
                "send" -> FakeJson.sendOk(fields["to"] as String)
                else -> error("unexpected $method")
            }
        }
        val receipt = fakeClient(transport).send(FakeJson.alice, "é".repeat(256)).okValue()
        assertEquals(SendReceipt(FakeJson.msgUuid, FakeJson.alice, FakeJson.rcptUuid, "hello"), receipt)
        assertEquals(listOf("access_status", "send"), transport.methods())
    }

    @Test fun requestAccessCachesStatusForLaterOperations() {
        val transport = FakeTransport { method, _ ->
            when (method) {
                "request_access" -> FakeJson.status("pending")
                "inbox" -> FakeJson.err("App access is not approved")
                else -> error("unexpected $method")
            }
        }
        val client = fakeClient(transport)
        assertEquals(AccessStatus.PENDING, client.requestAccess().okValue().status)
        assertEquals(PathweftError.Kind.WAITING_FOR_APPROVAL, client.inbox().errKind())
        assertEquals(listOf("request_access", "inbox"), transport.methods())
    }

    @Test fun notApprovedWaitingAndRevokedAreToldApart() {
        fun clientFor(status: String): PathweftClient {
            val transport = FakeTransport { method, _ ->
                when (method) {
                    "access_status" -> FakeJson.status(status)
                    else -> FakeJson.err("App access is not approved")
                }
            }
            return fakeClient(transport)
        }
        assertEquals(PathweftError.Kind.NOT_APPROVED, clientFor("none").contacts().errKind())
        assertEquals(PathweftError.Kind.WAITING_FOR_APPROVAL, clientFor("pending").contacts().errKind())

        val transport = FakeTransport { method, _ ->
            when (method) {
                "access_status" -> FakeJson.status("approved")
                "send" -> FakeJson.sendOk()
                else -> FakeJson.err("App access is not approved")
            }
        }
        val client = fakeClient(transport)
        assertTrue(client.send(FakeJson.alice, "hi").isOk)
        // The owner revokes after the approval this client saw: the same refusal is now REVOKED.
        assertEquals(PathweftError.Kind.REVOKED, client.contacts().errKind())
    }

    @Test fun busyTimedOutAndRefusedKeepTheProvidersWords() {
        fun sendClient(errorText: String): PathweftClient {
            val transport = FakeTransport { method, _ ->
                when (method) {
                    "access_status" -> FakeJson.status()
                    else -> FakeJson.err(errorText)
                }
            }
            return fakeClient(transport)
        }
        assertEquals(PathweftError.Kind.BUSY, sendClient("Pathweft is busy. Try again.").send(FakeJson.alice, "hi").errKind())
        assertEquals(PathweftError.Kind.BUSY, sendClient("Pathweft is still clearing what this app left earlier. Try again.").queue(FakeJson.alice, "hi").errKind())
        assertEquals(PathweftError.Kind.TIMED_OUT, sendClient("Pathweft app request timed out").inbox().errKind())

        val refused = sendClient("recipient is outside the app grant").send(FakeJson.alice, "hi")
        assertEquals(PathweftError.Kind.REFUSED, refused.errKind())
        assertEquals("recipient is outside the app grant", refused.errMessage())
        assertEquals(
            PathweftError.Kind.REFUSED,
            sendClient("delivery not confirmed before timeout").send(FakeJson.alice, "hi").errKind(),
        )
        assertEquals(
            PathweftError.Kind.REFUSED,
            sendClient("node is stopped").inbox().errKind(),
        )
    }

    @Test fun malformedAnswersBecomeInvalidResponse() {
        fun clientReturning(answer: String?): PathweftClient =
            fakeClient(FakeTransport { method, _ -> if (method == "access_status") FakeJson.status() else answer })

        assertEquals(PathweftError.Kind.INVALID_RESPONSE, clientReturning(null).inbox().errKind())
        assertEquals(PathweftError.Kind.INVALID_RESPONSE, clientReturning("not json{").inbox().errKind())
        assertEquals(
            PathweftError.Kind.INVALID_RESPONSE,
            clientReturning(JSONObject().put("ok", true).toString()).inbox().errKind(),
        )
        assertEquals(
            PathweftError.Kind.INVALID_RESPONSE,
            clientReturning(FakeJson.ok(JSONObject().put("message_id", FakeJson.msgUuid)).toString()).send(FakeJson.alice, "hi").errKind(),
        )

        val throwing = fakeClient(PathweftTransport { _, _ -> throw IllegalStateException("provider gone") })
        assertEquals(PathweftError.Kind.INVALID_RESPONSE, throwing.accessStatus().errKind())
    }

    @Test fun contactsParseAndRejectMalformedIds() {
        val ok = FakeTransport { method, _ ->
            when (method) {
                "access_status" -> FakeJson.status()
                else -> FakeJson.ok(JSONObject().put("contacts", JSONArray(listOf(FakeJson.alice, FakeJson.bob))))
            }
        }
        assertEquals(listOf(FakeJson.alice, FakeJson.bob), fakeClient(ok).contacts().okValue())

        val bad = FakeTransport { method, _ ->
            when (method) {
                "access_status" -> FakeJson.status()
                else -> FakeJson.ok(JSONObject().put("contacts", JSONArray(listOf("not-hex"))))
            }
        }
        assertEquals(PathweftError.Kind.INVALID_RESPONSE, fakeClient(bad).contacts().errKind())
    }

    @Test fun invalidAndNullAnswersClearTheCachedStatus() {
        for (badAnswer in listOf<String?>("not json{", null)) {
            var inboxCalls = 0
            val transport = FakeTransport { method, _ ->
                when (method) {
                    "access_status" -> FakeJson.status()
                    "inbox" -> {
                        inboxCalls++
                        if (inboxCalls == 1) badAnswer else FakeJson.ok(
                            JSONObject().put("entries", JSONArray()).put("expired", 0),
                        )
                    }
                    else -> error("unexpected $method")
                }
            }
            val client = fakeClient(transport)
            assertEquals(PathweftError.Kind.INVALID_RESPONSE, client.inbox().errKind())
            assertTrue(client.inbox().isOk)
            assertEquals(listOf("access_status", "inbox", "access_status", "inbox"), transport.methods())
        }
    }

    @Test fun callAsyncFromTheMainThreadSucceedsWhenTheBlockRunsInTheBackground() {
        val caller = Thread.currentThread()
        val transport = FakeTransport { method, _ ->
            if (method == "access_status") FakeJson.status() else error("unexpected $method")
        }
        // Only the calling thread counts as "main" here, as in a click handler.
        val client = fakeClient(transport, isMainThread = { Thread.currentThread() === caller })
        val executor = java.util.concurrent.Executors.newSingleThreadExecutor()
        try {
            val latch = java.util.concurrent.CountDownLatch(1)
            var delivered: PathweftResult<AccessStatusInfo>? = null
            client.callAsync<AccessStatusInfo>(executor, { result -> delivered = result; latch.countDown() }) {
                client.accessStatus()
            }
            assertTrue(latch.await(10, java.util.concurrent.TimeUnit.SECONDS))
            assertEquals(AccessStatus.APPROVED, delivered!!.okValue().status)
        } finally {
            executor.shutdownNow()
        }
    }

    @Test fun callAsyncWithAMainThreadExecutorIsRefusedLoudly() {
        val caller = Thread.currentThread()
        val transport = FakeTransport { _, _ -> FakeJson.status() }
        val client = fakeClient(transport, isMainThread = { Thread.currentThread() === caller })
        var answered = false
        try {
            client.callAsync<AccessStatusInfo>({ runnable -> runnable.run() }, { answered = true }) { client.accessStatus() }
            fail("expected the main-thread refusal to throw")
        } catch (expected: IllegalStateException) {
            assertTrue(expected.message!!.contains("main thread"))
        }
        assertFalse(answered)
    }

    @Test fun callAsyncTurnsBlockExceptionsIntoRefusedResults() {
        val transport = FakeTransport { _, _ -> FakeJson.status() }
        val client = fakeClient(transport)
        val direct = java.util.concurrent.Executor { runnable -> runnable.run() }
        for (blockError in listOf(RuntimeException("boom"), IllegalStateException("the app's own"))) {
            var delivered: PathweftResult<AccessStatusInfo>? = null
            client.callAsync<AccessStatusInfo>(direct, { result -> delivered = result }) { throw blockError }
            assertEquals(PathweftError.Kind.REFUSED, delivered!!.errKind())
            assertEquals(blockError.message, delivered!!.errMessage())
        }
    }

    @Test fun callAsyncUsesTheSimpleClassNameWhenTheExceptionHasNoMessage() {
        val client = fakeClient(FakeTransport { _, _ -> FakeJson.status() })
        val direct = java.util.concurrent.Executor { runnable -> runnable.run() }
        var delivered: PathweftResult<AccessStatusInfo>? = null
        client.callAsync<AccessStatusInfo>(direct, { result -> delivered = result }) {
            throw IllegalStateException()
        }
        assertEquals(PathweftError.Kind.REFUSED, delivered!!.errKind())
        assertEquals("IllegalStateException", delivered!!.errMessage())
    }

    @Test fun callAsyncRestoresTheInterruptFlagAndReportsRefused() {
        val client = fakeClient(FakeTransport { _, _ -> FakeJson.status() })
        val direct = java.util.concurrent.Executor { runnable -> runnable.run() }
        var delivered: PathweftResult<AccessStatusInfo>? = null
        client.callAsync<AccessStatusInfo>(direct, { result -> delivered = result }) {
            throw InterruptedException("stop waiting")
        }
        assertEquals(PathweftError.Kind.REFUSED, delivered!!.errKind())
        assertEquals("stop waiting", delivered!!.errMessage())
        assertTrue("interrupt flag restored", Thread.currentThread().isInterrupted)
        // Clear the flag again so later tests on this thread are unaffected.
        Thread.interrupted()
    }

    @Test fun impostorHoldingTheAuthorityMapsToInvalidProvider() {
        val transport = PathweftTransport { _, _ ->
            throw PathweftProviderOwnerException(
                "Content provider com.pathweft.app.apps belongs to 'com.example.impostor', not the verified com.pathweft.app; refusing to call it",
            )
        }
        val result = fakeClient(transport).accessStatus()
        assertEquals(PathweftError.Kind.INVALID_PROVIDER, result.errKind())
        assertTrue(result.errMessage().contains("com.example.impostor"))
    }

}
