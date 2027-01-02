package org.estudely.pathweft

import android.content.Context
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout

/**
 * The plain content of the group invitation review window (E-141): the group's name first, who invites, the app
 * line only for another app's group, the people in the group, one sentence, and a text button that opens the full
 * technical details. Names stay on at most two lines and are already cleaned by [GroupInviteReview].
 */
internal class GroupInviteContent(context: Context, private val look: Look) : LinearLayout(context) {
    private val name = look.label(24f, look.ink, look.bold).apply {
        id = R.id.group_invite_name
        maxLines = 2
        ellipsize = TextUtils.TruncateAt.END
        setLineSpacing(0f, 1.05f)
    }
    private val invites = look.label(16.5f, look.ink, look.medium).apply {
        id = R.id.group_invite_inviter
        maxLines = 2
        ellipsize = TextUtils.TruncateAt.END
    }
    private val app = look.label(15.5f, look.soft).apply {
        id = R.id.group_invite_app
        maxLines = 2
        ellipsize = TextUtils.TruncateAt.END
    }
    private val members = look.label(15.5f, look.ink).apply {
        id = R.id.group_invite_members
        setLineSpacing(0f, 1.15f)
    }
    private val sentence = look.label(16f, look.ink).apply {
        id = R.id.group_invite_sentence
        setLineSpacing(0f, 1.15f)
    }
    private val details = look.internetTextButton(context, context.getString(R.string.groups_invite_details), look.live) { toggle() }.apply {
        id = R.id.group_invite_details
        gravity = Gravity.START or Gravity.CENTER_VERTICAL
        setPadding(0, look.px(8f), look.px(16f), look.px(8f))
        minimumHeight = look.px(48f)
        maxLines = 1
    }
    private val detailsText = look.label(15f, look.soft).apply {
        id = R.id.group_invite_details_text
        setLineSpacing(0f, 1.12f)
        includeFontPadding = true
    }
    private var open = false
    private var onToggle: (Boolean) -> Unit = {}

    init {
        id = R.id.group_invite_content
        orientation = VERTICAL
        setPadding(look.px(20f), 0, look.px(20f), look.px(4f))
        add(name)
        add(invites, 6f)
        add(app, 4f)
        add(members, 12f)
        add(sentence, 12f)
        add(details, 8f)
        add(detailsText, 4f)
    }

    private fun add(view: View, top: Float = 0f) {
        addView(view, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(top) })
    }

    private fun toggle() {
        open = !open
        detailsText.visibility = if (open) VISIBLE else GONE
        onToggle(open)
    }

    fun bind(plan: GroupInviteReview.Plan, detailsOpen: Boolean, onToggle: (Boolean) -> Unit) {
        this.onToggle = onToggle
        open = detailsOpen
        name.text = plan.name.orEmpty()
        name.visibility = if (plan.name.isNullOrEmpty()) GONE else VISIBLE
        invites.text = plan.invites.orEmpty()
        invites.visibility = if (plan.invites.isNullOrEmpty()) GONE else VISIBLE
        app.text = plan.app.orEmpty()
        app.visibility = if (plan.app.isNullOrEmpty()) GONE else VISIBLE
        members.text = plan.members.orEmpty()
        members.visibility = if (plan.members.isNullOrEmpty()) GONE else VISIBLE
        sentence.text = plan.sentence
        sentence.visibility = if (plan.sentence.isBlank()) GONE else VISIBLE
        val hasDetails = plan.hasDetails
        details.visibility = if (hasDetails) VISIBLE else GONE
        detailsText.text = plan.details.orEmpty()
        detailsText.visibility = if (hasDetails && open) VISIBLE else GONE
    }
}
