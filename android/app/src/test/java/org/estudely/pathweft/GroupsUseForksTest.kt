package org.estudely.pathweft

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/**
 * D-67 (E-74 review M2): the History fact of a group's page does not count a fork made only of accepted adds by one
 * admin, which several invitations open at once give. Every other conflict counts as before. The rows are shaped as
 * `group show` gives them: one row per event of a conflict, and for an `author_fork` the node's `accepted_adds_only`.
 */
class GroupsUseForksTest {
    private val group = "1".repeat(64)
    private val admin = "a".repeat(64)
    private val member = "b".repeat(64)
    private val noGaps = "Known log gaps: 0. Zero known gaps does not prove the history is complete."

    private fun event(number: Int) = number.toString().padStart(64, '0')

    private fun row(kind: String, index: Int, event: String, accepted: Boolean = true) = JSONObject()
        .put("report", "conflict").put("kind", kind).put("event", event).put("accepted", accepted)
        .put("conflict_index", index)

    /** The rows of one `author_fork` of [author]; [addsOnly] is the node's field, left out when null. */
    private fun fork(author: String, events: List<Int>, addsOnly: Any?, accepted: Boolean = true, index: Int = 0) =
        events.map { number ->
            row("author_fork", index, event(number), accepted).put("member", author)
                .also { if (addsOnly != null) it.put("accepted_adds_only", addsOnly) }
        }

    private fun rejected(number: Int, reason: String) =
        JSONObject().put("report", "rejected_event").put("event", event(number)).put("reason", reason)

    private fun detail(rows: List<JSONObject>): GroupsUse.Detail {
        val reports = JSONArray()
        rows.forEach { reports.put(it) }
        val show = JSONObject().put("group", group).put("name", "Several").put("owner_is_member", true)
            .put("members", JSONArray()).put("counts", JSONObject().put("missing", 0).put("waiting", 0))
            .put("reports", reports)
        return GroupsUse.parseDetail(show, null)
    }

    @Test fun aForkOfAcceptedAddsByOneAdminIsNotCountedOrShown() {
        // Three invitations accepted at once: three adds by the admin from the same membership.
        val added = detail(fork(admin, listOf(1, 2, 3), addsOnly = true))
        assertEquals(0, added.conflicts)
        assertEquals(noGaps, GroupsUse.gapsText(added))
        assertFalse(GroupsUse.showsAsConflict(fork(admin, listOf(1), addsOnly = true).single()))
    }

    @Test fun everyOtherForkStillCountsAsBefore() {
        val cases = listOf(
            "a mixed fork: an add and a removal by one admin" to fork(admin, listOf(1, 2), addsOnly = false),
            "an add and a role change by one admin" to fork(admin, listOf(3, 4), addsOnly = false),
            "a role-change fork: two promotions" to fork(admin, listOf(5, 6), addsOnly = false),
            "a fork by a member who is no admin: two leaves" to fork(member, listOf(7, 8), addsOnly = false),
            // A removal against adds: another admin removed this admin while it added two people; the rules did not
            // accept the adds, so the node does not mark the fork, and the rejected adds show as well.
            "a removal against adds" to fork(admin, listOf(9, 10), addsOnly = false, accepted = false) +
                listOf(rejected(9, "attacked"), rejected(10, "attacked")),
            "a replacement beside an add" to fork(admin, listOf(11, 12), addsOnly = false),
            "a node without the field" to fork(admin, listOf(13, 14), addsOnly = null),
            "the field not as a boolean" to fork(admin, listOf(15, 16), addsOnly = "true"),
        )
        for ((case, rows) in cases) {
            val shown = detail(rows)
            assertEquals(case, 2, shown.conflicts)
            assertTrue(case, GroupsUse.gapsText(shown).lines().contains("2 conflict rows in the log."))
        }
        assertEquals("2 rejected events in the log.", GroupsUse.gapsText(detail(cases[4].second)).lines().last())
    }

    @Test fun everyOtherKindOfConflictStillCounts() {
        val others = listOf(
            row("mutual_removal", 0, event(1)).put("senior", true),
            row("mutual_removal", 0, event(2), accepted = false).put("senior", false),
            row("cycle", 1, event(3), accepted = false),
            row("last_admin_kept", 2, event(4)),
            // Only an author fork can be left out, even if another row carried the field.
            row("member_cap", 3, event(5)).put("accepted_adds_only", true),
            // A row without a kind, as older test answers have it.
            JSONObject().put("report", "conflict").put("conflict_index", 4),
        )
        val shown = detail(others)
        assertEquals(6, shown.conflicts)
        assertEquals("$noGaps\n6 conflict rows in the log.", GroupsUse.gapsText(shown))
    }

    @Test fun aForkLeftOutLeavesEveryOtherRowCounted() {
        // The adds of three invitations, one of which found the group full (its own `member_cap` row), beside a mutual
        // removal of two other admins and one rejected event.
        val rows = fork(admin, listOf(1, 2, 3), addsOnly = true) +
            listOf(row("member_cap", 1, event(3)), row("mutual_removal", 2, event(4)), row("mutual_removal", 2, event(5)),
                rejected(6, "attacked"))
        val shown = detail(rows)
        assertEquals(3, shown.conflicts)
        assertEquals(1, shown.rejected)
        assertEquals("$noGaps\n3 conflict rows in the log.\n1 rejected event in the log.", GroupsUse.gapsText(shown))
    }
}
