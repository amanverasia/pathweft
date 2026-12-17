package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.graphics.Typeface
import android.view.View
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONArray
import org.json.JSONObject
import java.text.DateFormat
import java.util.Date

/**
 * Announcement feeds on a personal phone: follow a feed from its card, read its posts, unfollow.
 * The phone only reads; it never publishes and never serves catch-up. Names and post text are untrusted
 * and are shown as plain text through [FeedText].
 */
class FeedDialogs(private val activity: Activity, private val scan: () -> Unit) {
    private var current: AlertDialog? = null

    private fun request(operation: String, payload: JSONObject = JSONObject(), done: (JSONObject) -> Unit) {
        try {
            NodeController.submit(operation, payload) { response -> activity.ifOpen { done(response) } }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
            Toast.makeText(activity, "Pathweft is busy. Try again in a moment.", Toast.LENGTH_SHORT).show()
        }
    }

    private fun error(response: JSONObject) = FeedText.clean(response.optString("error", "Operation failed"), 200)

    private fun column(): LinearLayout = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(48, 24, 48, 24)
    }

    private fun text(column: LinearLayout, value: String, mono: Boolean = false) = TextView(activity).apply {
        text = value // plain text: never HTML, never linkified
        setPadding(0, 12, 0, 12)
        if (mono) typeface = Typeface.MONOSPACE
        column.addView(this)
    }

    private fun builder(title: String, column: LinearLayout): AlertDialog.Builder {
        current?.dismiss()
        return AlertDialog.Builder(activity).setTitle(title).setView(ScrollView(activity).apply { addView(column) })
    }

    private fun present(dialog: AlertDialog): AlertDialog { current = dialog; dialog.show(); return dialog }

    /** The Feeds button. Feeds live in the running node, so the network must be started first. */
    fun showFeeds() {
        if (!NodeController.running) {
            val column = column()
            text(column, "Start the network first. Feeds are kept and updated by the running Pathweft network.")
                .id = R.id.feeds_notice
            present(builder("Feeds", column).setNegativeButton("Close", null).create())
            return
        }
        request("feed_list") { response ->
            if (!response.optBoolean("ok")) {
                val column = column()
                text(column, error(response)).id = R.id.feeds_notice
                present(builder("Feeds", column).setNegativeButton("Close", null).create())
                return@request
            }
            val list = response.getJSONArray("result")
            val column = column()
            text(column, "Feeds are public announcements signed by one publisher. This phone only reads them.")
            if (list.length() == 0) text(column, "You are not following any feeds.").id = R.id.feeds_empty
            for (index in 0 until list.length()) {
                val feed = feedAt(list, index)
                text(column, FeedText.row(feed)).apply {
                    id = R.id.feed_row
                    isClickable = true
                    setOnClickListener { showRead(feed.key) }
                }
            }
            present(builder("Feeds", column)
                .setNegativeButton("Close", null)
                .setPositiveButton("Follow a feed") { _, _ -> showFollow() }.create())
        }
    }

    private fun feedAt(list: JSONArray, index: Int): FeedText.Feed {
        val feed = list.getJSONObject(index)
        return FeedText.Feed(
            key = feed.getString("key"),
            name = feed.optString("name").takeIf { !feed.isNull("name") && it.isNotEmpty() },
            feedId = feed.optString("feed_id"),
            posts = feed.optInt("posts"),
            warning = feed.optString("warning").takeIf { !feed.isNull("warning") && it.isNotEmpty() })
    }

    /** Paste a card (or scan one). On failure the node's message is shown and the card is kept. */
    fun showFollow(prefill: String = "", message: String? = null) {
        val column = column()
        text(column, "Scan the feed's QR code, or paste its feed card. You will see the posts its publisher signs.")
        val input = EditText(activity).apply {
            id = R.id.feed_card_input
            hint = "pathweft:feed/1/…"
            typeface = Typeface.MONOSPACE
            textSize = 12f
            setText(prefill)
        }
        column.addView(input)
        val problem = text(column, message.orEmpty()).apply {
            id = R.id.feeds_error
            visibility = if (message == null) View.GONE else View.VISIBLE
            setTextColor(activity.getColor(R.color.pw_wait))
        }
        val dialog = present(builder("Follow a feed", column)
            .setNegativeButton("Cancel", null)
            .setNeutralButton("Scan") { _, _ -> scan() }
            .setPositiveButton("Follow", null).create())
        // Stay open on failure so the person can fix the card; Cancel and Scan close as usual.
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener { button ->
            val card = input.text.toString().trim()
            if (card.isEmpty()) {
                problem.text = "Paste or scan a feed card first."
                problem.visibility = View.VISIBLE
                return@setOnClickListener
            }
            button.isEnabled = false
            request("feed_follow", JSONObject().put("card", card)) { response ->
                if (response.optBoolean("ok")) {
                    dialog.dismiss()
                    Toast.makeText(activity, "Following feed", Toast.LENGTH_SHORT).show()
                    showFeeds()
                } else {
                    button.isEnabled = true
                    problem.text = error(response)
                    problem.visibility = View.VISIBLE
                }
            }
        }
    }

    /** A card from the scanner goes straight to the node; failures reopen the paste dialog with the node's message. */
    fun followScanned(card: String) = request("feed_follow", JSONObject().put("card", card)) { response ->
        if (response.optBoolean("ok")) {
            Toast.makeText(activity, "Following feed", Toast.LENGTH_SHORT).show()
            showFeeds()
        } else showFollow(card, error(response))
    }

    fun showRead(key: String) = request("feed_read", JSONObject().put("key", key)) { response ->
        if (!response.optBoolean("ok")) {
            Toast.makeText(activity, error(response), Toast.LENGTH_LONG).show()
            return@request
        }
        val feed = response.getJSONObject("result")
        val posts = feed.getJSONArray("posts").let { array ->
            (0 until array.length()).map {
                val post = array.getJSONObject(it)
                FeedText.Post(post.getLong("number"), post.getString("text"), post.optBoolean("corrected"),
                    post.getLong("expires_ms"))
            }
        }
        val title = FeedText.title(feed.optString("name").takeIf { !feed.isNull("name") },
            feed.optString("feed_id"))
        val column = column()
        feed.optString("warning").takeIf { !feed.isNull("warning") && it.isNotEmpty() }?.let {
            text(column, "Warning: ${FeedText.clean(it, FeedText.MAX_WARNING)}").id = R.id.feed_warning
        }
        if (posts.isEmpty()) text(column, "No posts yet.").id = R.id.feed_no_posts
        val format = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT)
        for (post in FeedText.newestFirst(posts)) {
            text(column, FeedText.post(post) { format.format(Date(it)) }).id = R.id.feed_post
        }
        present(builder(title, column)
            .setPositiveButton("Back") { _, _ -> showFeeds() }
            .setNeutralButton("Unfollow") { _, _ -> confirmUnfollow(feed.getString("key"), title) }
            .create())
    }

    private fun confirmUnfollow(key: String, title: String) {
        current?.dismiss()
        current = AlertDialog.Builder(activity).setTitle("Unfollow this feed?")
            .setMessage("You will stop receiving \"$title\" and the posts held on this phone are deleted.")
            .setNegativeButton("Cancel") { _, _ -> showRead(key) }
            .setPositiveButton("Unfollow") { _, _ ->
                request("feed_unfollow", JSONObject().put("key", key)) { response ->
                    if (response.optBoolean("ok")) showFeeds()
                    else Toast.makeText(activity, error(response), Toast.LENGTH_LONG).show()
                }
            }.show()
    }
}
