package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/** For tests in which no earlier installation has anything to clean up. */
private fun AppAccessRegistry.request(store: KeyValueStore, caller: AppCaller) = request(store, caller) { fail() }

/** D-39 on Android: the per-app Groups switch, its storage rules and the `group_status` request fields. */
class AppGroupsTest {
    private class MemoryStore(var failWrites: Boolean = false) : KeyValueStore {
        val data = LinkedHashMap<String, String>()
        override fun getString(key: String, default: String?): String? = data[key] ?: default
        override fun putString(key: String, value: String): Boolean {
            if (failWrites) return false
            data[key] = value
            return true
        }
        override fun putStrings(entries: Map<String, String>): Boolean {
            if (failWrites) return false
            data.putAll(entries)
            return true
        }
    }

    private fun caller(pkg: String = "org.example.chat", signer: String = "aa", installedAt: Long = 100L) =
        AppCaller(pkg, listOf(signer), installedAt)

    private val alice = "a".repeat(64)
    private val chat = caller()

    private fun approved(store: MemoryStore, registry: AppAccessRegistry, app: AppCaller = chat) {
        registry.request(store, app)
        registry.approve(store, app, listOf(alice)) { app }
    }

    @Test fun theSwitchIsOffForEveryNewRequestAndEveryApprovedApp() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        registry.request(store, chat)
        assertFalse(registry.grant(store, chat)!!.groups)
        registry.approve(store, chat, listOf(alice)) { chat }
        assertFalse(registry.grant(store, chat)!!.groups)
        assertFalse(registry.list(store).single().groups)
        // The saved record of an app that never used the switch has no `groups` key at all.
        assertFalse(store.data.getValue(AppAccessRegistry.RECORDS).contains("groups"))
    }

    @Test fun onlyAnApprovedAppCanHaveTheSwitchAndAPendingOrUnknownAppIsRefused() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        registry.request(store, chat)
        // A pending request has no grant to put it on.
        val pending = assertThrows(IllegalStateException::class.java) { registry.setGroups(store, chat, true) }
        assertEquals("Approve this app before changing its groups permission.", pending.message)
        assertFalse(registry.grant(store, chat)!!.groups)
        // An app that never asked is the same "request changed" refusal as for any other change.
        val unknown = assertThrows(IllegalStateException::class.java) {
            registry.setGroups(store, caller("org.example.notes"), true)
        }
        assertEquals("This request changed. Open it again.", unknown.message)
    }

    @Test fun aChangedAppCannotBeGivenTheSwitch() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        approved(store, registry)
        // The same package with another signer, or reinstalled later, does not match the saved request.
        for (changed in listOf(caller(signer = "bb"), caller(installedAt = 999L))) {
            val error = assertThrows(IllegalStateException::class.java) { registry.setGroups(store, changed, true) }
            assertEquals("This request changed. Open it again.", error.message)
        }
        assertFalse(registry.grant(store, chat)!!.groups)
    }

    @Test fun theOwnerTurnsItOnAndOffAndTheRecordHasTheKeyOnlyWhileOn() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        approved(store, registry)
        registry.setGroups(store, chat, true)
        assertTrue(registry.grant(store, chat)!!.groups)
        assertTrue(registry.list(store).single().groups)
        assertTrue(JSONObject(store.data.getValue(AppAccessRegistry.RECORDS)).getJSONObject(chat.packageName)
            .getBoolean("groups"))
        registry.setGroups(store, chat, false)
        assertFalse(registry.grant(store, chat)!!.groups)
        assertFalse(store.data.getValue(AppAccessRegistry.RECORDS).contains("groups"))
        // Turning it off again changes nothing and is not an error.
        registry.setGroups(store, chat, false)
        assertFalse(registry.grant(store, chat)!!.groups)
    }

    @Test fun approvingAgainKeepsTheSwitchAndEditingContactsDoesNotTouchIt() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        approved(store, registry)
        registry.setGroups(store, chat, true)
        registry.approve(store, chat, emptyList()) { chat }
        val after = registry.grant(store, chat)!!
        assertTrue(after.groups)
        assertEquals(emptyList<String>(), after.contacts)
        registry.approve(store, chat, listOf(alice, "b".repeat(64))) { chat }
        assertTrue(registry.grant(store, chat)!!.groups)
    }

    @Test fun revokingClearsTheSwitchAndANewRequestStartsWithItOff() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        approved(store, registry)
        registry.setGroups(store, chat, true)
        registry.revoke(store, chat)
        assertNull(registry.grant(store, chat))
        assertFalse(store.data.getValue(AppAccessRegistry.RECORDS).contains("groups"))
        assertTrue(registry.request(store, chat))
        assertFalse(registry.grant(store, chat)!!.groups)
        registry.approve(store, chat, listOf(alice)) { chat }
        assertFalse(registry.grant(store, chat)!!.groups)
    }

    @Test fun theSwitchOfOneAppDoesNotTouchAnother() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        val notes = caller("org.example.notes")
        approved(store, registry, chat)
        approved(store, registry, notes)
        registry.setGroups(store, chat, true)
        assertTrue(registry.grant(store, chat)!!.groups)
        assertFalse(registry.grant(store, notes)!!.groups)
    }

    @Test fun aFailedSaveIsReportedAndKeepsTheOldValue() {
        val store = MemoryStore()
        val registry = AppAccessRegistry()
        approved(store, registry)
        store.failWrites = true
        assertThrows(IllegalStateException::class.java) { registry.setGroups(store, chat, true) }
        store.failWrites = false
        // The registry stopped after the failed save, as for every other change; a new one reads the file.
        assertFalse(AppAccessRegistry().grant(store, chat)!!.groups)
    }

    @Test fun theSwitchSurvivesAnewRegistryReadingTheSameStore() {
        val store = MemoryStore()
        approved(store, AppAccessRegistry())
        AppAccessRegistry().setGroups(store, chat, true)
        assertTrue(AppAccessRegistry().grant(store, chat)!!.groups)
    }

    @Test fun refusalFollowsTheGrant() {
        assertEquals("App access is not approved", AppGroups.refusal(null))
        assertEquals("App access is not approved", AppGroups.refusal(AppGrant(chat, null)))
        assertEquals("App access is not approved", AppGroups.refusal(AppGrant(chat, null, groups = true)))
        assertEquals("app has no groups permission", AppGroups.refusal(AppGrant(chat, listOf(alice))))
        assertEquals("app has no groups permission", AppGroups.refusal(AppGrant(chat, emptyList(), groups = false)))
        assertNull(AppGroups.refusal(AppGrant(chat, emptyList(), groups = true)))
        assertNull(AppGroups.refusal(AppGrant(chat, listOf(alice), groups = true)))
        // The text names no group and does not say whether any exists.
        assertFalse(AppGroups.NO_PERMISSION.contains("group status"))
    }

    @Test fun theOwnersRowSaysGroupsOnOnlyWhileTheSwitchIsOn() {
        assertEquals("Approved · 2 contacts", AppGroups.rowStatus("Approved · 2 contacts", false))
        assertEquals("Approved · 2 contacts · Groups on", AppGroups.rowStatus("Approved · 2 contacts", true))
    }

    @Test fun groupStatusTakesNoFieldOrOnlyANonNegativeStart() {
        fun validate(vararg fields: Pair<String, Any?>): JSONObject {
            val values = fields.toMap()
            return AppAccessProtocol.validateFields("group_status", values.keys) { values[it] }
        }
        assertEquals("""{"command":"group_status"}""", validate().toString())
        assertEquals(0, validate("start" to 0).getInt("start"))
        assertEquals(5, validate("start" to 5).getInt("start"))
        assertEquals(7L, validate("start" to 7L).getLong("start"))
        for (bad in listOf<Any?>(-1, -1L, "1", 1.5, null, true)) {
            assertThrows("start=$bad", IllegalArgumentException::class.java) { validate("start" to bad) }
        }
        // Nothing else is accepted: no channel, no group and no contact can be named by the app.
        for (field in listOf("channel", "group", "to", "contacts", "groups", "message_id")) {
            assertThrows(field, IllegalArgumentException::class.java) { validate(field to "x") }
        }
    }

    private val group = "c".repeat(64)
    private val message = "d".repeat(64)

    /** Every group method with a valid value for each required field. */
    private val requests: Map<String, Map<String, Any>> = mapOf(
        "group_status" to emptyMap(),
        "group_create" to mapOf("name" to "Hiking club"),
        "group_add" to mapOf("group" to group, "contact" to alice),
        "group_messages" to mapOf("group" to group),
        "group_message_read" to mapOf("group" to group, "message_id" to message),
        "group_message_forget" to mapOf("group" to group, "message_id" to message),
        "group_send" to mapOf("group" to group, "text" to "See you at nine"),
        "group_retract" to mapOf("group" to group, "target_msg_id" to message),
        "group_outbox" to mapOf("group" to group),
        "group_outbox_cancel" to mapOf("group" to group, "message_id" to message),
        "group_outbox_forget" to mapOf("group" to group, "message_id" to message),
    )

    private fun validate(method: String, fields: Map<String, Any?>): JSONObject =
        AppAccessProtocol.validateFields(method, fields.keys) { fields[it] }

    @Test fun everyGroupMethodTakesExactlyItsFields() {
        assertEquals(AppAccessProtocol.GROUP_METHODS, requests.keys)
        for ((method, fields) in requests) {
            val request = validate(method, fields)
            assertEquals(fields.keys + "command", request.keys().asSequence().toSet())
            assertEquals(method, request.getString("command"))
            for ((field, value) in fields) assertEquals(value, request.get(field))
            for (missing in fields.keys) {
                assertThrows("$method without $missing", IllegalArgumentException::class.java) {
                    validate(method, fields - missing)
                }
            }
            // An app cannot name a channel, a grant or the permission, or make an owner decision.
            for (extra in listOf("channel", "contacts", "groups", "to", "label", "offer")) {
                assertThrows("$method with $extra", IllegalArgumentException::class.java) {
                    validate(method, fields + (extra to alice))
                }
            }
        }
        for (owner in listOf("group_invite_accept", "group_invite_decline", "group_key_approve", "group_leave",
            "group_forget", "group_forget_app", "group_activity", "personal_messages")) {
            assertThrows(owner, IllegalStateException::class.java) { validate(owner, emptyMap()) }
        }
    }

    @Test fun groupIdsAndLimitsAreCheckedBeforeTheNodeIsAsked() {
        for ((method, fields) in requests) {
            for (field in fields.keys intersect setOf("group", "contact", "message_id", "target_msg_id")) {
                for (bad in listOf<Any?>("", "c".repeat(63), "C".repeat(64), "g".repeat(64), 7, null)) {
                    assertThrows("$method $field=$bad", IllegalArgumentException::class.java) {
                        validate(method, fields + (field to bad))
                    }
                }
            }
        }
        for (method in listOf("group_send", "group_retract")) {
            val limited = validate(method, requests.getValue(method) + mapOf("lifetime_ms" to 60_000L, "hops" to 2))
            assertEquals(60_000L, limited.getLong("lifetime_ms"))
            assertEquals(2, limited.getInt("hops"))
            for (bad in listOf("hops" to 0, "hops" to 9, "hops" to "2", "lifetime_ms" to 999, "lifetime_ms" to 604_800_001L)) {
                assertThrows("$method $bad", IllegalArgumentException::class.java) {
                    validate(method, requests.getValue(method) + bad)
                }
            }
        }
        for (method in listOf("group_messages", "group_outbox")) {
            assertEquals(4, validate(method, mapOf("group" to group, "start" to 4)).getInt("start"))
            assertThrows(IllegalArgumentException::class.java) { validate(method, mapOf("group" to group, "start" to -1)) }
        }
        assertThrows(IllegalArgumentException::class.java) {
            validate("group_send", mapOf("group" to group, "text" to "x".repeat(513)))
        }
    }

    /** The Groups switch covers exactly the methods of one advertised feature (E-17). */
    @Test fun groupMethodsAreTheFeatureGroups() {
        assertTrue("groups" in AppAccessProtocol.FEATURES)
        assertEquals(AppAccessProtocol.GROUP_METHODS, AppAccessProtocol.featureMethods("groups"))
        // The list says what Pathweft can do. Whether the owner turned Groups on is not in the answer (D-40).
        val answers = listOf(true, false).map { on ->
            AppAccessProtocol.statusResponse(AppGrant(chat, listOf(alice), groups = on)).toString()
        }
        assertEquals(answers[0], answers[1])
    }

    private val on = AppGrant(chat, listOf(alice), groups = true)
    private val off = on.copy(groups = false)
    private val done = JSONObject().put("ok", true).put("result", JSONObject().put("secret", "group text"))

    @Test fun aGroupRequestReachesTheNodeOnlyWithApprovalAndTheSwitch() {
        for (method in AppAccessProtocol.GROUP_METHODS) {
            val request = JSONObject().put("command", method)
            for ((grant, error) in listOf(null to AppGroups.NOT_APPROVED, AppGrant(chat, null) to AppGroups.NOT_APPROVED,
                off to AppGroups.NO_PERMISSION)) {
                val reply = AppGroups.answer(request, { grant }) { _, _ -> error("$method reached the node") }
                assertFalse(reply.getBoolean("ok"))
                assertEquals(error, reply.getString("error"))
            }
            val reply = AppGroups.answer(request, { on }) { contacts, groups ->
                assertEquals(listOf(alice), contacts)
                assertTrue(groups)
                done
            }
            assertSame(done, reply)
        }
    }

    @Test fun aChangeWhileTheNodeAnswersWithholdsAGroupAnswer() {
        for ((after, error) in listOf(null to AppGroups.NOT_APPROVED, off to AppGroups.NO_PERMISSION)) {
            var current: AppGrant? = on
            val reply = AppGroups.answer(JSONObject().put("command", "group_messages"), { current }) { _, _ ->
                current = after
                done
            }
            assertEquals(error, reply.getString("error"))
            assertFalse(reply.toString().contains("group text"))
        }
    }

    @Test fun aOneToOneRequestNeverCarriesTheGroupsPermission() {
        for (method in listOf("send", "queue", "outbox", "inbox", "inbox_read", "outbox_cancel")) {
            val request = JSONObject().put("command", method)
            for (grant in listOf(on, off)) {
                assertSame(done, AppGroups.answer(request, { grant }) { contacts, groups ->
                    assertEquals(listOf(alice), contacts)
                    assertFalse(groups)
                    done
                })
            }
            val refused = AppGroups.answer(request, { null }) { _, _ -> error("$method reached the node") }
            assertEquals(AppGroups.NOT_APPROVED, refused.getString("error"))
        }
    }
}
