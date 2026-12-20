package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/** For tests in which no earlier installation has anything to clean up. */
private fun AppAccessRegistry.request(store: KeyValueStore, caller: AppCaller) = request(store, caller) { fail() }

class AppAccessRegistryTest {
    private class MemoryStore(var failWrites: Boolean = false) : KeyValueStore {
        val data = LinkedHashMap<String, String>()
        var writes = 0

        override fun getString(key: String, default: String?): String? = data[key] ?: default

        override fun putString(key: String, value: String): Boolean {
            writes++
            if (failWrites) return false
            data[key] = value
            return true
        }

        override fun putStrings(entries: Map<String, String>): Boolean {
            writes++
            if (failWrites) return false
            data.putAll(entries)
            return true
        }
    }

    private fun caller(pkg: String = "org.example.chat", signer: String = "aa", installedAt: Long = 100L) =
        AppCaller(pkg, listOf(signer), installedAt)

    private fun contactId(hexChar: Char): String = hexChar.toString().repeat(64)

    @Test fun revokeAndCancelSurviveTogetherAndReapprovalCannotLoseNewSends() {
        val store = MemoryStore()
        val app = caller()
        val name = app.packageName
        val registry = AppAccessRegistry()
        registry.request(store, app)
        registry.approve(store, app, emptyList()) { app }
        val before = store.writes
        registry.revoke(store, app)
        assertEquals(before + 1, store.writes)

        // Restart immediately after the commit, before notifying the worker.
        val restarted = AppAccessRegistry()
        assertNull(restarted.grant(store, app))
        assertEquals(setOf(name), restarted.pendingCancels(store))
        restarted.request(store, app)
        restarted.approve(store, app, emptyList()) { app }
        val waiting = mutableListOf("old")
        fun queue() = restarted.queue(store, name) {
            waiting.add("new")
            JSONObject().put("ok", true)
        }.getBoolean("ok")
        assertFalse(restarted.cancelWaiting(store, name) { false })
        assertFalse(queue())
        assertEquals(listOf("old"), waiting)
        assertTrue(restarted.cancelWaiting(store, name) { waiting.clear(); true })
        assertTrue(queue())
        assertTrue(AppAccessRegistry().cancelWaiting(store, name) { waiting.clear(); true })
        assertEquals(listOf("new"), waiting)
    }

    @Test fun failedCancelAcknowledgementBlocksNewQueueUntilRestart() {
        val store = MemoryStore()
        val app = caller()
        val registry = AppAccessRegistry()
        registry.request(store, app)
        registry.approve(store, app, emptyList()) { app }
        registry.revoke(store, app)
        registry.request(store, app)
        registry.approve(store, app, emptyList()) { app }
        store.failWrites = true
        assertThrows(IllegalStateException::class.java) {
            registry.cancelWaiting(store, app.packageName) { true }
        }
        assertThrows(IllegalStateException::class.java) {
            registry.queue(store, app.packageName) { fail("unexpected queue"); JSONObject() }
        }
        assertEquals(setOf(app.packageName), AppAccessRegistry().pendingCancels(store))
    }

    @Test fun channelNameValidation() {
        assertTrue(AppAccessProtocol.isValidChannelName("org.example.chat"))
        assertTrue(AppAccessProtocol.isValidChannelName("a1.b_2"))
        assertTrue(AppAccessProtocol.isValidChannelName("a." + "b".repeat(62)))

        assertFalse(AppAccessProtocol.isValidChannelName(""))
        assertFalse(AppAccessProtocol.isValidChannelName("single"))
        assertFalse(AppAccessProtocol.isValidChannelName("Org.example.chat"))
        assertFalse(AppAccessProtocol.isValidChannelName("org.example-chat"))
        assertFalse(AppAccessProtocol.isValidChannelName("org.1chat"))
        assertFalse(AppAccessProtocol.isValidChannelName("a." + "b".repeat(63)))
    }

    /** A group tells its channel to phones that may have another build of Pathweft, so it is not this build's package. */
    @Test fun theBuiltInChatHasOneFixedChannelThatNoOtherAppGets() {
        assertEquals("com.pathweft.app", AppAccessProtocol.CHAT_CHANNEL)
        assertTrue(AppAccessProtocol.isValidChannelName(AppAccessProtocol.CHAT_CHANNEL))
        assertFalse(AppAccessProtocol.isAppChannel(AppAccessProtocol.CHAT_CHANNEL))
        // Every other app keeps its own package name as its channel.
        assertTrue(AppAccessProtocol.isAppChannel("org.example.chat"))
        assertFalse(AppAccessProtocol.isAppChannel("single"))
    }

    /** E-17: every status answer (`access_status` and `request_access`) adds the protocol fields. */
    @Test fun statusResponseCarriesProtocolVersionStatusAndFeatures() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val chat = caller()
        fun check(grant: AppGrant?, status: String) {
            val response = AppAccessProtocol.statusResponse(grant)
            assertTrue(response.getBoolean("ok"))
            val result = response.getJSONObject("result")
            assertEquals(status, result.getString("status"))
            assertEquals(1, result.getInt("protocol_version"))
            assertEquals("preview", result.getString("protocol_status"))
            assertEquals(
                listOf("send", "queue", "outbox_cancel", "outbox_forget", "inbox", "groups", "contacts"),
                List(result.getJSONArray("features").length()) { result.getJSONArray("features").getString(it) },
            )
            // Nothing else is in the answer: the fields are only added. The Groups switch is not shown (D-40).
            assertEquals(
                setOf("status", "protocol_version", "protocol_status", "features"),
                result.keys().asSequence().toSet(),
            )
        }
        check(registry.grant(store, chat), "none")
        registry.request(store, chat)
        check(registry.grant(store, chat), "pending")
        registry.approve(store, chat, emptyList()) { chat }
        check(registry.grant(store, chat), "approved")
    }

    /** E-17: a feature names the methods an app may call, and every method is in the base set or a feature. */
    @Test fun everyFeatureNamesAcceptedMethodsAndEveryMethodBelongsToOne() {
        val allMethods = setOf(
            "request_access", "access_status", "contacts", "send", "queue", "outbox",
            "outbox_cancel", "outbox_forget", "inbox", "inbox_read", "inbox_forget",
            "group_status", "group_create", "group_add", "group_messages", "group_message_read", "group_message_forget",
            "group_send", "group_retract", "group_outbox", "group_outbox_cancel", "group_outbox_forget",
        )
        assertEquals(AppAccessProtocol.FEATURES.size, AppAccessProtocol.FEATURES.toSet().size)
        val covered = HashSet(AppAccessProtocol.BASE_METHODS)
        for (feature in AppAccessProtocol.FEATURES) {
            assertTrue("feature name $feature", Regex("[a-z][a-z0-9_]*").matches(feature))
            val methods = AppAccessProtocol.featureMethods(feature)
            assertTrue(feature, methods.isNotEmpty())
            for (method in methods) {
                // The method exists: an unknown one throws "Unknown app operation".
                AppAccessProtocol.expectedFields(method)
                assertTrue("$method is listed under two features", covered.add(method))
            }
        }
        assertEquals(allMethods, covered)
        assertThrows(IllegalStateException::class.java) { AppAccessProtocol.featureMethods("no_such_feature") }
        // `access_status` and `request_access` take no fields, so they can be called by any version.
        for (method in AppAccessProtocol.BASE_METHODS) {
            assertEquals(emptySet<String>(), AppAccessProtocol.expectedFields(method))
        }
    }

    @Test fun requestApproveEditAndRevokeLifecycle() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val chat = caller("org.example.chat")
        val notes = caller("org.example.notes")
        val alice = contactId('a')
        val bob = contactId('b')

        assertEquals("none", AppAccessProtocol.statusResponse(registry.grant(store, chat)).getJSONObject("result").getString("status"))
        assertFalse(AppAccessProtocol.contactsResponse(registry.grant(store, chat)).getBoolean("ok"))

        assertTrue(registry.request(store, notes))
        assertTrue(registry.request(store, chat))
        assertFalse(registry.request(store, chat))

        assertEquals(listOf("org.example.chat", "org.example.notes"), registry.list(store).map { it.caller.packageName })

        val pending = registry.grant(store, chat)
        assertEquals("pending", AppAccessProtocol.statusResponse(pending).getJSONObject("result").getString("status"))
        val deniedContacts = AppAccessProtocol.contactsResponse(pending)
        assertFalse(deniedContacts.getBoolean("ok"))
        assertEquals("App access is not approved", deniedContacts.getString("error"))

        registry.approve(store, chat, listOf(alice)) { chat }
        val approved = registry.grant(store, chat)
        assertEquals("approved", AppAccessProtocol.statusResponse(approved).getJSONObject("result").getString("status"))
        val contactsReply = AppAccessProtocol.contactsResponse(approved)
        assertTrue(contactsReply.getBoolean("ok"))
        assertEquals(JSONArray(listOf(alice)).toString(), contactsReply.getJSONObject("result").getJSONArray("contacts").toString())

        registry.approve(store, chat, listOf(bob)) { chat }
        val updatedReply = AppAccessProtocol.contactsResponse(registry.grant(store, chat))
        assertEquals(JSONArray(listOf(bob)).toString(), updatedReply.getJSONObject("result").getJSONArray("contacts").toString())

        registry.revoke(store, chat)
        assertNull(registry.grant(store, chat))
        assertEquals("none", AppAccessProtocol.statusResponse(null).getJSONObject("result").getString("status"))
        assertEquals(listOf("org.example.notes"), registry.list(store).map { it.caller.packageName })
    }

    @Test fun blockedContactsAreLeftOutOfAnAppsContactList() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val chat = caller()
        val alice = contactId('a')
        val bob = contactId('b')
        registry.request(store, chat)
        registry.approve(store, chat, listOf(alice, bob)) { chat }
        val grant = registry.grant(store, chat)

        val reply = AppAccessProtocol.contactsResponse(grant, setOf(bob))
        assertTrue(reply.getBoolean("ok"))
        assertEquals(JSONArray(listOf(alice)).toString(), reply.getJSONObject("result").getJSONArray("contacts").toString())
        // Blocking someone outside the grant changes nothing, and unblocking shows the contact again.
        val unrelated = AppAccessProtocol.contactsResponse(grant, setOf(contactId('c')))
        assertEquals(JSONArray(listOf(alice, bob)).toString(), unrelated.getJSONObject("result").getJSONArray("contacts").toString())
        // An app that is not approved still gets the same refusal, blocked or not.
        assertFalse(AppAccessProtocol.contactsResponse(null, setOf(bob)).getBoolean("ok"))
    }

    @Test fun emptyContactApprovalIsDistinctFromPending() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val chat = caller()
        registry.request(store, chat)
        registry.approve(store, chat, emptyList()) { chat }

        val grant = registry.grant(store, chat)
        assertEquals("approved", AppAccessProtocol.statusResponse(grant).getJSONObject("result").getString("status"))
        val contacts = AppAccessProtocol.contactsResponse(grant)
        assertTrue(contacts.getBoolean("ok"))
        assertEquals(0, contacts.getJSONObject("result").getJSONArray("contacts").length())
    }

    @Test fun reinstallOrResignInvalidatesGrantAndBlocksApproveOrRevoke() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val v1 = caller("org.example.chat", signer = "aa", installedAt = 100L)
        val reinstalled = caller("org.example.chat", signer = "aa", installedAt = 200L)
        val resigned = caller("org.example.chat", signer = "bb", installedAt = 100L)
        val alice = contactId('a')

        registry.request(store, v1)
        registry.approve(store, v1, listOf(alice)) { v1 }

        assertNull(registry.grant(store, reinstalled))
        assertNull(registry.grant(store, resigned))

        val approveChanged = assertThrows(IllegalStateException::class.java) {
            registry.approve(store, v1, listOf(alice)) { reinstalled }
        }
        assertTrue(approveChanged.message!!.contains("This app changed"))

        val revokeChanged = assertThrows(IllegalStateException::class.java) {
            registry.revoke(store, resigned)
        }
        assertTrue(revokeChanged.message!!.contains("This request changed"))

        assertTrue(registry.request(store, resigned))
        val replacement = registry.grant(store, resigned)
        assertNotNull(replacement)
        assertNull(replacement!!.contacts)
    }

    @Test fun capsAndContactValidationAreEnforced() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        for (i in 0 until AppAccessRegistry.MAX_APPS) {
            assertTrue(registry.request(store, caller("org.example.app$i")))
        }
        assertThrows(IllegalStateException::class.java) {
            registry.request(store, caller("org.example.overflow"))
        }

        val target = caller("org.example.app0")
        val contacts = (1..32).map { "%064x".format(it) }
        registry.approve(store, target, contacts.take(16)) { target }
        registry.setGroups(store, target, true)
        val reopened = AppAccessRegistry()
        assertEquals(AppGrant(target, contacts.take(16), true), reopened.grant(store, target))
        reopened.approve(store, target, contacts) { target }

        assertThrows(IllegalArgumentException::class.java) {
            reopened.approve(store, target, contacts + "%064x".format(33)) { target }
        }
        assertThrows(IllegalArgumentException::class.java) {
            reopened.approve(store, target, listOf(contacts[0], contacts[0])) { target }
        }
        assertThrows(IllegalArgumentException::class.java) {
            reopened.approve(store, target, listOf("not-a-node-id")) { target }
        }
        val grant = AppAccessRegistry().grant(store, target)
        assertEquals(AppGrant(target, contacts, true), grant)
        val response = AppAccessProtocol.contactsResponse(grant, setOf(contacts.first()))
        val visible = response.getJSONObject("result").getJSONArray("contacts")
        assertEquals(contacts.drop(1), List(visible.length(), visible::getString))
    }

    private fun approved(registry: AppAccessRegistry, store: KeyValueStore, app: AppCaller) {
        registry.request(store, app)
        registry.approve(store, app, listOf(contactId('a'))) { app }
        registry.setGroups(store, app, true)
    }

    @Test fun aReportedUninstallCleansUpAndEndsTheApproval() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val old = caller(installedAt = 100L)
        val notes = caller("org.example.notes")
        for (app in listOf(old, notes)) approved(registry, store, app)
        val cleaned = mutableListOf<String>()
        for (name in listOf("org.example.unknown", old.packageName)) {
            registry.forgetUninstalled(store, name, null) { cleaned += name }
        }
        assertEquals("messages can wait for a name nobody approved", listOf("org.example.unknown", old.packageName), cleaned)
        assertEquals(listOf(notes), registry.list(store).map { it.caller })
        assertNull(registry.grant(store, old))
    }

    @Test fun aLateUninstallReportLeavesAnApprovedNewInstallationAlone() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        approved(registry, store, caller(installedAt = 100L))
        val fresh = caller(installedAt = 900L)
        var cleanups = 0
        assertTrue(registry.request(store, fresh) { cleanups++ })
        assertEquals("noted before the owner can approve it", 1, cleanups)
        // Not approved yet, so everything that is stored is still the old one's.
        registry.forgetUninstalled(store, fresh.packageName, fresh) { cleanups++ }
        assertEquals(2, cleanups)
        assertEquals(AppGrant(fresh, null), registry.grant(store, fresh))

        registry.approve(store, fresh, listOf(contactId('b'))) { fresh }
        registry.forgetUninstalled(store, fresh.packageName, fresh) { cleanups++ }
        assertEquals("what is stored now is its own", 2, cleanups)
        assertEquals(listOf(contactId('b')), registry.grant(store, fresh)!!.contacts)
        // This time the approved installation itself is gone.
        registry.forgetUninstalled(store, fresh.packageName, caller(installedAt = 950L)) { cleanups++ }
        assertEquals(3, cleanups)
        assertNull(registry.grant(store, fresh))
    }

    /** An uninstall Android never reported shows only as a saved record from an earlier installation. */
    @Test fun aNewInstallationCleansUpAfterAnUnreportedUninstall() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val cleaned = mutableListOf<AppCaller>()
        fun ask(app: AppCaller) = registry.request(store, app) { cleaned += app }
        val old = caller(installedAt = 100L)
        ask(old)
        ask(old)
        ask(caller("org.example.notes", installedAt = 900L))
        registry.approve(store, old, listOf(contactId('a'))) { old }
        registry.setGroups(store, old, true)
        // Updated in place with a rotated key: the same installation, although it must be approved again.
        val rotated = caller(signer = "bb", installedAt = 100L)
        assertNull(registry.grant(store, rotated))
        ask(rotated)
        assertTrue(cleaned.isEmpty())

        val fresh = caller(signer = "bb", installedAt = 900L)
        assertNull(registry.grant(store, fresh))
        assertTrue(ask(fresh))
        assertFalse(ask(fresh))
        assertEquals(listOf(fresh), cleaned)
        assertEquals("the old approval and Groups switch do not carry over", AppGrant(fresh, null), registry.grant(store, fresh))
    }

    @Test fun aCleanupThatCannotBeNotedKeepsTheOldRecord() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val old = caller(installedAt = 100L)
        val fresh = caller(installedAt = 900L)
        registry.request(store, old)
        val noStorage: () -> Unit = { error("no storage") }
        assertThrows(IllegalStateException::class.java) { registry.request(store, fresh, noStorage) }
        assertThrows(IllegalStateException::class.java) {
            registry.forgetUninstalled(store, old.packageName, null, noStorage)
        }
        assertEquals(listOf(old), registry.list(store).map { it.caller })
        var noted = false
        assertTrue(registry.request(store, fresh) { noted = true })
        assertTrue("the next request tries again", noted)
    }

    /** With the name in use again, unusable records cannot show whose text it is. Its next request decides. */
    @Test fun whenTheRecordsCannotBeUsedOnlyAnAppThatIsGoneIsCleanedUp() {
        val store = MemoryStore(failWrites = true)
        val registry = AppAccessRegistry()
        assertThrows(IllegalStateException::class.java) { registry.request(store, caller()) }
        var cleanups = 0
        for ((installed, expected) in listOf(caller() to 0, null to 1)) {
            assertThrows(IllegalStateException::class.java) {
                registry.forgetUninstalled(store, caller().packageName, installed) { cleanups++ }
            }
            assertEquals(expected, cleanups)
        }
    }

    /** Revoking leaves the messages of an app, so its installation must still be told apart from a later one. */
    @Test fun aRevokedAppIsRecognisedWhenItIsInstalledAgain() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val old = caller(installedAt = 100L)
        val fresh = caller(installedAt = 900L)
        approved(registry, store, old)
        registry.revoke(store, old)
        assertTrue(registry.list(store).isEmpty())
        registry.request(store, old) // The same installation asks again: what is kept is its own.
        registry.revoke(store, old)
        assertThrows(IllegalStateException::class.java) { registry.request(store, fresh) { error("no storage") } }
        assertTrue(registry.list(store).isEmpty())
        var cleanups = 0
        assertTrue(registry.request(store, fresh) { cleanups++ })
        assertEquals("tried again, and before the owner can approve it", 1, cleanups)
        assertEquals("its record tells now", "[]", store.data[AppAccessRegistry.REVOKED])
        registry.revoke(store, fresh)
        registry.request(store, fresh)
    }

    @Test fun aLateUninstallReportLeavesARevokedNewInstallationAlone() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val fresh = caller(installedAt = 900L)
        approved(registry, store, fresh)
        registry.revoke(store, fresh)
        registry.forgetUninstalled(store, fresh.packageName, fresh) { fail("its messages stay until it is uninstalled") }
        var cleanups = 0
        registry.forgetUninstalled(store, fresh.packageName, null) { cleanups++ }
        assertEquals(1, cleanups)
        registry.request(store, caller(installedAt = 950L)) // Already cleaned up after that report.
    }

    @Test fun onlyTheLastRevokedAppsAreRemembered() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val apps = List(AppAccessRegistry.MAX_REVOKED + 1) { caller("org.example.app$it", installedAt = 100L) }
        for (app in apps) {
            registry.request(store, app)
            registry.revoke(store, app)
        }
        assertEquals(AppAccessRegistry.MAX_REVOKED, JSONArray(store.data[AppAccessRegistry.REVOKED]!!).length())
        val noticed = mutableListOf<String>()
        for (app in listOf(apps.first(), apps.last())) {
            registry.request(store, app.copy(installedAt = 900L)) { noticed += app.packageName }
        }
        assertEquals(listOf(apps.last().packageName), noticed)
    }

    @Test fun setAsideForOldIdentityMovesApprovalsAndClearsLiveRecords() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        registry.setAsideForOldIdentity(store, "old-identity-2026-11-20")
        assertTrue(store.data.isEmpty())

        val chat = caller()
        registry.request(store, chat)
        registry.approve(store, chat, listOf(contactId('a'))) { chat }
        val savedBefore = store.data[AppAccessRegistry.RECORDS]

        registry.setAsideForOldIdentity(store, "old-identity-2026-11-20")
        assertEquals("{}", store.data[AppAccessRegistry.RECORDS])
        assertEquals(savedBefore, store.data["set_aside_old-identity-2026-11-20"])
        assertTrue(registry.list(store).isEmpty())
    }

    @Test fun storageWriteFailureLocksRegistryUntilRestart() {
        val store = MemoryStore(failWrites = true)
        val registry = AppAccessRegistry()
        assertThrows(IllegalStateException::class.java) {
            registry.request(store, caller())
        }
        store.failWrites = false
        val locked = assertThrows(IllegalStateException::class.java) {
            registry.list(store)
        }
        assertTrue(locked.message!!.contains("Restart Pathweft"))
    }

    @Test fun protocolValidatesMethodsFieldsAndUtf8Length() {
        for (method in listOf("request_access", "access_status", "contacts", "inbox", "outbox")) {
            val req = AppAccessProtocol.validateFields(method, emptySet()) { null }
            assertEquals(method, req.getString("command"))
        }
        val sent = AppAccessProtocol.validateFields("send", setOf("to", "message")) {
            mapOf("to" to contactId('a'), "message" to "hello")[it]
        }
        assertEquals("send", sent.getString("command"))
        assertEquals("hello", sent.getString("message"))

        val queuedMinimal = AppAccessProtocol.validateFields("queue", setOf("to", "message")) {
            mapOf("to" to contactId('a'), "message" to "queued")[it]
        }
        assertEquals("queue", queuedMinimal.getString("command"))
        assertEquals(contactId('a'), queuedMinimal.getString("to"))
        assertEquals("queued", queuedMinimal.getString("message"))
        assertFalse(queuedMinimal.has("lifetime_ms"))
        assertFalse(queuedMinimal.has("hops"))

        val queuedFull = AppAccessProtocol.validateFields(
            "queue",
            setOf("to", "message", "lifetime_ms", "hops"),
        ) {
            mapOf(
                "to" to contactId('a'),
                "message" to "queued",
                "lifetime_ms" to AppAccessProtocol.MAX_LIFETIME_MS,
                "hops" to AppAccessProtocol.MAX_HOPS,
            )[it]
        }
        assertEquals(AppAccessProtocol.MAX_LIFETIME_MS, queuedFull.getLong("lifetime_ms"))
        assertEquals(AppAccessProtocol.MAX_HOPS, queuedFull.getInt("hops"))

        val queuedMinBounds = AppAccessProtocol.validateFields(
            "queue",
            setOf("to", "message", "lifetime_ms", "hops"),
        ) {
            mapOf(
                "to" to contactId('a'),
                "message" to "min",
                "lifetime_ms" to AppAccessProtocol.MIN_LIFETIME_MS.toInt(),
                "hops" to AppAccessProtocol.MIN_HOPS.toLong(),
            )[it]
        }
        assertEquals(AppAccessProtocol.MIN_LIFETIME_MS, queuedMinBounds.getLong("lifetime_ms"))
        assertEquals(AppAccessProtocol.MIN_HOPS, queuedMinBounds.getInt("hops"))

        for (badLifetime in listOf<Any?>(
            null,
            0L,
            AppAccessProtocol.MIN_LIFETIME_MS - 1,
            AppAccessProtocol.MAX_LIFETIME_MS + 1,
            "60000",
            60_000.0,
            true,
        )) {
            assertThrows(IllegalArgumentException::class.java) {
                AppAccessProtocol.validateFields("queue", setOf("to", "message", "lifetime_ms")) {
                    mapOf("to" to contactId('a'), "message" to "x", "lifetime_ms" to badLifetime)[it]
                }
            }
        }
        for (badHops in listOf<Any?>(null, 0, -1, 9, 9L, "2", 2.0, false)) {
            assertThrows(IllegalArgumentException::class.java) {
                AppAccessProtocol.validateFields("queue", setOf("to", "message", "hops")) {
                    mapOf("to" to contactId('a'), "message" to "x", "hops" to badHops)[it]
                }
            }
        }
        for (badExtras in listOf(
            setOf("to"),
            setOf("to", "message", "ttl_ms"),
            setOf("to", "message", "channel"),
            setOf("to", "message", "source"),
        )) {
            assertThrows(IllegalArgumentException::class.java) {
                AppAccessProtocol.validateFields("queue", badExtras) { "x" }
            }
        }
        assertThrows(IllegalArgumentException::class.java) {
            AppAccessProtocol.validateFields("queue", setOf("to", "message")) {
                if (it == "to") 123 else "hello"
            }
        }
        assertThrows(IllegalArgumentException::class.java) {
            AppAccessProtocol.validateFields("send", setOf("to", "message", "hops")) {
                if (it == "hops") 2 else "x"
            }
        }
        assertThrows(IllegalArgumentException::class.java) {
            AppAccessProtocol.validateFields("outbox", setOf("channel")) { "org.example.chat" }
        }

        for (method in listOf("inbox_read", "inbox_forget")) {
            val req = AppAccessProtocol.validateFields(method, setOf("message_id")) { "id-1" }
            assertEquals(method, req.getString("command"))
        }
        // S-21: an app may name the sender; it must be a node id, and nothing else is optional.
        for (method in listOf("inbox_read", "inbox_forget")) {
            val req = AppAccessProtocol.validateFields(method, setOf("message_id", "source")) {
                mapOf("message_id" to "id-1", "source" to contactId('b'))[it]
            }
            assertEquals(contactId('b'), req.getString("source"))
            assertFalse(AppAccessProtocol.validateFields(method, setOf("message_id")) { "id-1" }.has("source"))
            assertThrows(IllegalArgumentException::class.java) {
                AppAccessProtocol.validateFields(method, setOf("message_id", "source")) {
                    if (it == "source") "not-a-node" else "id-1"
                }
            }
            assertThrows(IllegalArgumentException::class.java) {
                AppAccessProtocol.validateFields(method, setOf("source")) { contactId('b') }
            }
        }
        assertThrows(IllegalArgumentException::class.java) {
            AppAccessProtocol.validateFields("send", setOf("to", "message", "source")) { contactId('a') }
        }

        // D-16: an app cancels or forgets one of its own queued sends by message id, and nothing else.
        for (method in listOf("outbox_cancel", "outbox_forget")) {
            val req = AppAccessProtocol.validateFields(method, setOf("message_id")) {
                mapOf("message_id" to "5f1c2f0e-0000-4000-8000-000000000001")[it]
            }
            assertEquals(method, req.getString("command"))
            assertEquals("5f1c2f0e-0000-4000-8000-000000000001", req.getString("message_id"))
            assertEquals(setOf("command", "message_id"), req.keys().asSequence().toSet())
            for (badKeys in listOf(
                emptySet(),
                setOf("channel"),
                setOf("message_id", "source"),
                setOf("message_id", "channel"),
                setOf("message_id", "lifetime_ms"),
            )) {
                assertThrows(IllegalArgumentException::class.java) {
                    AppAccessProtocol.validateFields(method, badKeys) { "x" }
                }
            }
            // The id is a string (the node checks that it is a UUID and that it is this app's entry).
            for (bad in listOf<Any?>(null, 42, 42L, true, 1.5)) {
                assertThrows(IllegalArgumentException::class.java) {
                    AppAccessProtocol.validateFields(method, setOf("message_id")) { bad }
                }
            }
            assertThrows(IllegalArgumentException::class.java) {
                AppAccessProtocol.validateFields(method, setOf("message_id")) { "x".repeat(513) }
            }
        }
        // The new names are not fields of other operations.
        for (method in listOf("queue", "outbox", "inbox")) {
            assertThrows(IllegalArgumentException::class.java) {
                AppAccessProtocol.validateFields(method, setOf("to", "message", "message_id")) { "x" }
            }
        }

        assertThrows(IllegalStateException::class.java) {
            AppAccessProtocol.validateFields("approve", emptySet()) { null }
        }
        assertThrows(IllegalArgumentException::class.java) {
            AppAccessProtocol.validateFields("inbox", setOf("channel")) { "x" }
        }
        assertThrows(IllegalArgumentException::class.java) {
            AppAccessProtocol.validateFields("send", setOf("to")) { "x" }
        }
        assertThrows(IllegalArgumentException::class.java) {
            AppAccessProtocol.validateFields("inbox_read", setOf("message_id")) { null }
        }

        val okMultiByte = "é".repeat(256) // 512 UTF-8 bytes
        assertEquals(512, okMultiByte.toByteArray(Charsets.UTF_8).size)
        AppAccessProtocol.validateFields("send", setOf("to", "message")) {
            if (it == "to") contactId('a') else okMultiByte
        }
        val tooLongMultiByte = "é".repeat(257) // 514 UTF-8 bytes (< 512 chars!)
        assertThrows(IllegalArgumentException::class.java) {
            AppAccessProtocol.validateFields("send", setOf("to", "message")) {
                if (it == "to") contactId('a') else tooLongMultiByte
            }
        }
    }

    @Test fun summaryAndDisplaySortPutPendingFirstAlphabetically() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val zPending = caller("org.example.z_pending")
        val aPending = caller("org.example.a_pending")
        val bApproved = caller("org.example.b_approved")
        val aApproved = caller("org.example.a_approved")
        for (app in listOf(zPending, bApproved, aPending, aApproved)) {
            assertTrue(registry.request(store, app))
        }
        registry.approve(store, bApproved, listOf(contactId('b'))) { bApproved }
        registry.approve(store, aApproved, listOf(contactId('a'), contactId('c'))) { aApproved }

        val grants = registry.list(store)
        assertEquals(AppAccessSummary(pending = 2, approved = 2), AppAccessRegistry.summarize(grants))
        assertEquals(
            listOf(
                "org.example.a_pending",
                "org.example.z_pending",
                "org.example.a_approved",
                "org.example.b_approved",
            ),
            AppAccessRegistry.sortForDisplay(grants).map { it.caller.packageName },
        )
    }

    /** E-66: a deleted contact leaves every grant at once, the groups switch and the other contacts stay. */
    @Test fun aDeletedContactLeavesEveryGrant() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val chat = caller()
        val notes = caller("org.example.notes")
        val pending = caller("org.example.pending")
        registry.request(store, chat)
        registry.approve(store, chat, listOf(contactId('a'), contactId('b'))) { chat }
        registry.setGroups(store, chat, true)
        registry.request(store, notes)
        registry.approve(store, notes, listOf(contactId('b'))) { notes }
        registry.request(store, pending)
        val before = store.data.toMap()
        assertEquals("nothing names it: nothing is saved", 0, registry.removeContact(store, contactId('c')))
        assertEquals(before, store.data.toMap())
        assertEquals(2, registry.removeContact(store, contactId('b')))
        assertEquals(AppGrant(chat, listOf(contactId('a')), true), registry.grant(store, chat))
        assertEquals(AppGrant(notes, emptyList()), registry.grant(store, notes))
        assertEquals("a request still waits for the owner", AppGrant(pending, null), registry.grant(store, pending))
        val visible = AppAccessProtocol.contactsResponse(registry.grant(store, notes)).getJSONObject("result").getJSONArray("contacts")
        assertEquals(0, visible.length())
        // A failed save is reported, as every other change of the registry.
        store.failWrites = true
        assertThrows(IllegalStateException::class.java) { registry.removeContact(store, contactId('a')) }
    }
}
