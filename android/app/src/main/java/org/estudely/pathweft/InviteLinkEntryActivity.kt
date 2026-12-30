package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.os.Bundle

/**
 * The only hand-over an invite link takes into the app: through this process's memory, never through
 * an intent extra or data. Android keeps the first intent of a task, so a link left in an intent could
 * outlive the page that read it; a memory hand-over cannot. After process death nothing is handed
 * over, and the invite page says so instead of showing a stale link.
 */
internal object InviteLinkHandover {
    internal data class Taken(val handed: Boolean, val link: InviteLink?, val fromClipboard: Boolean = false)

    private var handed = false
    private var link: InviteLink? = null
    private var fromClipboard = false

    fun hand(link: InviteLink?, fromClipboard: Boolean = false) {
        this.link = link
        this.fromClipboard = fromClipboard
        handed = true
    }

    /** Take the handed-over link (null link with [Taken.handed] set means a refused link was handed). */
    fun take(): Taken {
        val taken = Taken(handed, link, fromClipboard)
        handed = false
        link = null
        fromClipboard = false
        return taken
    }
}

/**
 * The exported front door for invite links (the App Link filter lives here, not on the page):
 * a NoDisplay trampoline with no page and no state of its own. It checks the action and data, hands
 * the parsed link to the not-exported invite page through [InviteLinkHandover] only, and finishes at
 * once, so it never appears in recents and keeps no invite. Its empty taskAffinity puts it in a task
 * of its own, never Pathweft's: without that, being started with NEW_TASK from a cold start made the
 * trampoline (link and all) the base intent of Pathweft's task, and Pathweft vanished from recents.
 * It connects nothing and turns nothing on; the page does its own checks and waits for a tap there.
 */
internal class InviteLinkEntryActivity : Activity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        InviteLinkHandover.hand(inviteOpenLink(intent.action, intent.data?.toString()), fromClipboard = false)
        startActivity(Intent(this, InviteOpenActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
        finish()
    }
}
