package org.estudely.pathweft

import android.app.Activity
import android.app.Dialog
import android.os.Bundle
import android.view.View

/*
 * Debug only, for the on-screen checks of the group invitation review window (E-141): ready, details open and
 * loading in light and dark, and large text. It shows the real [GroupInviteContent] inside the same safe dialog
 * with fixed buttons, against fixed invitation data, and never ships in a release build.
 */
class InvitationPreviewActivity : Activity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        val look = Look(this)
        setContentView(View(this).apply { setBackgroundColor(look.ground) })
        val variant = intent.getStringExtra("variant") ?: "ready"
        val detailsOpen = variant == "details" || intent.getBooleanExtra("details", false)
        val plan = when (variant) {
            "loading" -> GroupInviteReview.plan(collectingInvitation(), emptyMap(), ownId = ME)
            else -> GroupInviteReview.plan(readyInvitation(), mapOf(SAM to "Sam"), appLabel = "Pathweft Mini",
                ownId = ME, claimedName = intent.getStringExtra("claimed"))
        }
        val content = GroupInviteContent(this, look)
        val dialog = safeDialog(GroupInviteReview.TITLE, listOf(content), listOf(
            SafeButton(Dialog.BUTTON_NEUTRAL, getString(R.string.groups_invite_close)) { finish() },
            SafeButton(Dialog.BUTTON_NEGATIVE, getString(R.string.groups_invite_decline)) {},
            SafeButton(Dialog.BUTTON_POSITIVE, getString(R.string.groups_invite_accept)) {},
        ))
        content.bind(plan, detailsOpen) {}
        dialog.setOnDismissListener { finish() }
        dialog.show()
        val accept = dialog.findViewById<View>(android.R.id.button1)
        if (accept != null && !plan.canAccept) accept.visibility = View.INVISIBLE
        val decline = dialog.findViewById<View>(android.R.id.button2)
        if (decline != null && !plan.canDecline) decline.visibility = View.INVISIBLE
    }

    private fun readyInvitation() = GroupsUse.Invitation(
        group = "e73a6eb0d2874f7c9c2b8c4c1e6a0f0e73a6eb0d2874f7c9c2b8c4c1e6a0f0e",
        offer = "offer-preview-ready",
        peerKey = SAM,
        inviterId = SAM,
        inviterCode = "67595 94196 36312 16634 70252 28003",
        addEventId = "05d43524e200cff6ab95554ee6a0c3eac13e66fc158fa7c08f57e0b7dd46f2c9",
        outbound = false,
        phase = "ready",
        expiresMs = 1_800_000_000_000L,
        name = "Table night",
        channel = "org.estudely.pathweft.mini",
        members = listOf(ME, SAM, UNKNOWN),
    )

    private fun collectingInvitation() = GroupsUse.Invitation(
        group = "e73a6eb0d2874f7c9c2b8c4c1e6a0f0e73a6eb0d2874f7c9c2b8c4c1e6a0f0e",
        offer = "offer-preview-loading",
        peerKey = SAM,
        inviterId = SAM,
        inviterCode = null,
        addEventId = null,
        outbound = false,
        phase = "collecting",
        expiresMs = 1_800_000_000_000L,
        name = null,
        channel = null,
        members = emptyList(),
    )

    companion object {
        private val ME = "a".repeat(64)
        private val SAM = "b".repeat(64)
        private val UNKNOWN = "c".repeat(64)
    }
}
