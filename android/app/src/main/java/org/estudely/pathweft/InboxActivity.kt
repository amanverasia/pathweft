package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.app.NotificationManager
import android.content.Intent
import android.graphics.Typeface
import android.os.Bundle
import android.os.SystemClock
import android.provider.Settings
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.text.style.RelativeSizeSpan
import android.text.style.StyleSpan
import android.view.Gravity
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout
import java.text.DateFormat
import java.util.Date

/** The inbox is a view of saved chat, not a log of notifications or the last few live events. */
class InboxActivity : Activity() {
    private lateinit var root: LinearLayout
    private var names = emptyMap<String, String>()
    private var generation = 0
    private var revision = -1L
    private var refreshAt = 0L
    private var displayed: ChatInbox.Snapshot? = null
    private val stamp = DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT)
    private val refresh = Runnable { load(generation) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        NodeController.initialize(this)
        root = GroupsScreen.column(this, R.id.inbox_root)
    }

    override fun onResume() {
        super.onResume()
        val seq = ++generation
        displayed = null
        root.removeAllViews()
        root.addView(GroupsScreen.note(this, getString(R.string.inbox_loading)))
        GroupsScreen.loadPinned(this) { pinned ->
            runOnUiThread {
                if (seq != generation) return@runOnUiThread
                names = pinned?.names.orEmpty()
                load(seq)
            }
        }
    }

    override fun onPause() {
        ++generation
        root.removeCallbacks(refresh)
        super.onPause()
    }

    private fun load(seq: Int) {
        if (!NodeController.running) {
            show(null)
            return
        }
        // Events invalidate the list promptly. An occasional full read also covers expiry,
        // membership changes and arrivals that fell out of the bounded native event buffer.
        val current = NodeController.chatRevision
        if (displayed != null && revision == current && SystemClock.elapsedRealtime() < refreshAt) {
            root.postDelayed(refresh, 1_000)
            return
        }
        NodeController.loadInbox { snapshot ->
            runOnUiThread {
                if (generation != seq) return@runOnUiThread
                revision = current
                refreshAt = SystemClock.elapsedRealtime() + if (snapshot?.incomplete == false) 15_000 else 3_000
                if (snapshot == null || snapshot != displayed) show(snapshot)
                if (snapshot != null && !snapshot.incomplete && revision == NodeController.chatRevision) {
                    ChatNotifications.clear(this, invitation = false)
                }
                root.postDelayed(refresh, if (snapshot == null) 3_000 else 1_000)
            }
        }
    }

    private fun show(snapshot: ChatInbox.Snapshot?) {
        displayed = snapshot
        root.removeAllViews()
        root.addView(GroupsScreen.heading(this, R.string.inbox_title, size = 26f, top = 0))
        if (!NodeController.running) {
            root.addView(GroupsScreen.note(this, getString(R.string.inbox_stopped), R.id.inbox_status))
            mainButton()
            return
        }
        if (snapshot == null || snapshot.incomplete) {
            root.addView(GroupsScreen.note(this, getString(R.string.inbox_partial), R.id.inbox_status))
            if (snapshot == null) return
        } else {
            val note = when {
                snapshot.rows.isEmpty() -> getString(R.string.inbox_empty)
                snapshot.unread == 0 -> getString(R.string.inbox_all_read)
                else -> getString(R.string.inbox_unread, snapshot.unread)
            }
            root.addView(GroupsScreen.note(this, note, R.id.inbox_status))
        }
        val actions = LinearLayout(this)
        actions.addView(GroupsScreen.button(this, getString(R.string.inbox_new_chat), R.id.inbox_new_chat) {
            chooseContact(snapshot.contacts)
        }.apply { isEnabled = snapshot.contacts.isNotEmpty() }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        actions.addView(GroupsScreen.button(this, getString(R.string.groups_title), R.id.inbox_groups) {
            openGroups()
        }, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        root.addView(actions)
        if (snapshot.invitations > 0) {
            val label = resources.getQuantityString(R.plurals.inbox_review_count, snapshot.invitations, snapshot.invitations)
            root.addView(GroupsScreen.button(this, label, R.id.inbox_invites) { openGroups() })
        }
        if (snapshot.contacts.isEmpty() && !snapshot.incomplete) {
            root.addView(GroupsScreen.note(this, getString(R.string.inbox_no_contacts)))
            mainButton()
        }
        for (row in snapshot.rows) addRow(row)
        if (!getSystemService(NotificationManager::class.java).areNotificationsEnabled()) {
            root.addView(GroupsScreen.button(this, getString(R.string.inbox_alerts_off)) {
                startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, packageName))
            })
        }
    }

    private fun mainButton() {
        root.addView(GroupsScreen.button(this, getString(R.string.inbox_main)) {
            startActivity(Intent(this, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
            finish()
        })
    }

    private fun openGroups() = startActivity(Intent(this, GroupsActivity::class.java))

    private fun chooseContact(contacts: List<String>) {
        val choices = contacts.sortedBy { GroupChat.contact(it, names).lowercase() }
        AlertDialog.Builder(this).setTitle(R.string.inbox_new_chat)
            .setItems(choices.map { GroupChat.contact(it, names) }.toTypedArray()) { _, index ->
                open(ChatKey(choices[index], false), null)
            }.setNegativeButton(android.R.string.cancel, null).show()
    }

    private fun open(key: ChatKey, name: String?) {
        val extra = if (key.group) GroupDetailActivity.EXTRA_GROUP else GroupChatActivity.EXTRA_CONTACT
        startActivity(Intent(this, GroupChatActivity::class.java).putExtra(extra, key.id).putExtra("name", name))
    }

    private fun addRow(row: ChatInbox.Row) {
        val key = row.key
        val label = if (key.group) row.name else names[key.id]?.let { FeedText.clean(it, GroupsUse.NAME_CAP) }
        val kind = getString(if (key.group) R.string.inbox_group else R.string.inbox_personal, SavedMessages.shortId(key.id))
        val title = label?.takeIf { it.isNotBlank() } ?: kind
        val line = SpannableStringBuilder(title)
        val flags = Spanned.SPAN_EXCLUSIVE_EXCLUSIVE
        line.setSpan(RelativeSizeSpan(1.15f), 0, line.length, flags)
        if (row.unread > 0) {
            line.append("   ·   ").append(getString(R.string.inbox_unread, row.unread))
            line.setSpan(StyleSpan(Typeface.BOLD), 0, line.length, flags)
            line.setSpan(ForegroundColorSpan(0xff006759.toInt()), 0, line.length, flags)
        }
        val meta = listOfNotNull(kind.takeUnless { title == kind },
            stamp.format(Date(row.timeMs)).takeIf { row.timeMs > 0 }).joinToString("   ·   ")
        if (meta.isNotEmpty()) {
            line.append("\n")
            val start = line.length
            line.append(meta)
            line.setSpan(RelativeSizeSpan(0.86f), start, line.length, flags)
        }
        line.append("\n").append(row.preview)
        root.addView(GroupsScreen.button(this, line, R.id.inbox_row) { open(key, row.name) }.apply {
            gravity = Gravity.START or Gravity.CENTER_VERTICAL
            textSize = 15f
        })
    }
}
