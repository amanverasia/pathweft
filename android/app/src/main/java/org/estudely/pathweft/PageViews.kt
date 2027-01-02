package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.json.JSONObject
import java.util.concurrent.Executors

/**
 * The quiet "Add page" button beside the photo button (48 dp) and the page bubble drawn in a chat.
 * Report, Block and Delete sit in the bubble's hold menu (main decision 5).
 */
internal object PageButtons {
    fun create(context: Context, look: Look): TextView = TextView(context).apply {
        id = R.id.pages_add_button
        text = context.getString(R.string.pages_add_page)
        setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 13.5f)
        setTextColor(look.live)
        typeface = look.semibold
        gravity = Gravity.CENTER
        minHeight = look.px(48f)
        minimumHeight = look.px(48f)
        minWidth = look.px(48f)
        minimumWidth = look.px(48f)
        setPadding(look.px(4f), 0, look.px(4f), 0)
        background = look.press(null)
        isClickable = true
        isFocusable = true
        speaksAsButton()
        visibility = View.GONE
    }

    fun show(button: View, visible: Boolean) {
        button.visibility = if (visible) View.VISIBLE else View.GONE
    }
}

internal class PageBubbleRow(
    context: Context,
    private val look: Look,
    private val colors: ChatColors,
    private val actions: ChatActions,
) : LinearLayout(context), ChatRowView {
    private val bubble = LinearLayout(context)
    private val title = look.label(16f, look.ink, look.semibold)
    private val warning = look.label(13.5f, look.wait, look.semibold)
    private val author = look.label(13.5f, look.soft, look.medium)
    private val passed = look.label(13f, look.soft)
    private val date = look.label(13f, look.soft)
    private val status = look.label(13.5f, look.soft)
    private var shown: PageItem? = null
    private var menu: android.widget.PopupWindow? = null

    init {
        orientation = HORIZONTAL
        bubble.id = R.id.pages_bubble
        bubble.orientation = LinearLayout.VERTICAL
        bubble.setPadding(look.px(14f), look.px(11f), look.px(14f), look.px(10f))
        title.id = R.id.pages_bubble_title
        title.maxLines = 4
        warning.id = R.id.pages_bubble_warning
        warning.setPadding(0, look.px(4f), 0, 0)
        author.id = R.id.pages_bubble_author
        passed.id = R.id.pages_bubble_passed
        date.id = R.id.pages_bubble_date
        status.id = R.id.pages_bubble_status
        date.setPadding(0, look.px(6f), 0, 0)
        status.setPadding(0, look.px(4f), 0, 0)
        passed.setPadding(0, look.px(2f), 0, 0)
        bubble.addView(title, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        bubble.addView(warning, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        bubble.addView(author, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
        bubble.addView(passed, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        bubble.addView(date, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        bubble.addView(status, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        addView(bubble)
        bubble.isFocusable = true
        bubble.isClickable = true
        bubble.setOnClickListener { shown?.let { actions.openPage(it.id) } }
        bubble.setOnLongClickListener {
            val item = shown ?: return@setOnLongClickListener false
            menu?.dismiss()
            val entries = PageModel.pageBubbleMenu(item.mine || item.own).map { entry ->
                val run: () -> Unit = when (entry.id) {
                    R.id.pages_report -> { { actions.reportPage(item.id) } }
                    R.id.pages_bubble_block -> { { actions.blockPage(item.id) } }
                    else -> { { actions.deletePage(item.id) } }
                }
                Triple(entry.id, entry.label, run)
            }
            menu = showChatMenu(bubble, look, entries, if (item.mine) Gravity.END else Gravity.START)
            true
        }
    }

    override fun accepts(item: ChatItem) = item is ChatItem.SitePage

    override fun bind(item: ChatItem) {
        val page = (item as ChatItem.SitePage).item
        shown = page
        val share = if (resources.configuration.fontScale >= 1.3f) 0.9f else 0.82f
        val width = (resources.displayMetrics.widthPixels * share).toInt() - look.px(24f)
        bubble.layoutParams = LayoutParams(width.coerceAtLeast(look.px(160f)), WRAP_CONTENT)
        gravity = if (page.mine) Gravity.END else Gravity.START
        val fill = if (page.mine) colors.mine else colors.theirs
        bubble.background = GradientDrawable().apply { cornerRadius = look.dp(14f); setColor(fill) }
        val texts = ResourcePageTexts(resources)
        title.text = PageHtml.cleanLine(page.title, 80).ifEmpty { texts.text(PageMsg.PAGE_WORD) }
        val warningText = PageModel.conflictWarning(page.conflict, texts)
        warning.text = warningText ?: ""
        warning.visibility = if (warningText == null) View.GONE else View.VISIBLE
        val lines = PageModel.authorLines(page, texts)
        author.text = lines.primary
        if (lines.passed.isNullOrEmpty()) passed.visibility = View.GONE else {
            passed.visibility = View.VISIBLE
            passed.text = lines.passed
        }
        date.text = if (page.publishMs > 0) PageModel.pageDateLine(page.publishMs, texts) else ""
        date.visibility = if (date.text.isEmpty()) View.GONE else View.VISIBLE
        val now = System.currentTimeMillis()
        val times = ChatTimes(java.time.ZoneId.systemDefault(), java.util.Locale.getDefault(),
            android.text.format.DateFormat.is24HourFormat(context))
        val line = when {
            page.gone -> texts.text(PageMsg.TAKEN_DOWN)
            page.replaced -> texts.text(PageMsg.REPLACED_BY_NEWER)
            page.reason == "page_future" -> texts.text(PageMsg.STATUS_FUTURE)
            page.mine -> PhotoModel.bubbleLine(PageModel.pageItemToPhotoForStatus(page), ResourcePhotoTexts(resources),
                times, now, ResourceChatTexts(resources))
            else -> PageModel.statusLine(page, texts)
        }
        status.text = line
        status.visibility = if (line.isEmpty()) View.GONE else View.VISIBLE
        status.setTextColor(if (page.gone || page.reason == "page_future") look.wait else look.soft)
        status.typeface = if (page.gone || page.reason == "page_future") look.semibold else look.text
        contentDescription = listOf(
            title.text.toString(), warning.takeIf { it.visibility == View.VISIBLE }?.text?.toString(),
            author.text.toString(),
            passed.takeIf { it.visibility == View.VISIBLE }?.text?.toString(),
            date.takeIf { it.visibility == View.VISIBLE }?.text?.toString(),
            status.text.toString(),
        ).filterNotNull().joinToString(", ")
    }
}

internal fun Look.pageRounded(color: Int, radius: Float = 12f): GradientDrawable =
    GradientDrawable().apply { cornerRadius = dp(radius); setColor(color) }

internal data class PagePassTarget(val id: String, val name: String, val group: Boolean)

/** The page dialogs: report, block (by author and optionally the contact), delete, and the pass-on chooser. */
internal object PageDialogs {
    private val worker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "page-dialog").apply { isDaemon = true }
    }
    private val main = Handler(Looper.getMainLooper())

    fun passTargets(activity: Activity, done: (List<PagePassTarget>) -> Unit) {
        val pinned = try { NodeController.contactSettings() } catch (_: Exception) { "{}" }
        val keys = try { JSONObject(pinned).optJSONArray("contacts") } catch (_: Exception) { null }
        val savedNames = try {
            JSONObject(activity.getSharedPreferences("contacts", Activity.MODE_PRIVATE).getString("names", "{}") ?: "{}")
        } catch (_: Exception) { JSONObject() }
        val pinnedIds = mutableListOf<String>()
        val pinnedNames = HashMap<String, String>()
        if (keys != null && keys.length() > 0) {
            NodeController.submit("contact_ids", JSONObject().put("keys", keys)) { response ->
                if (response.optBoolean("ok")) {
                    val found = response.optJSONObject("result")?.optJSONArray("contacts")
                    val entries = ContactChoices.split(List(found?.length() ?: 0) {
                        val item = found!!.getJSONObject(it)
                        ContactChoices.Entry(item.getString("key"), item.optString("id").ifEmpty { null },
                            item.optString("error").ifEmpty { null })
                    })
                    for (entry in entries.usable) {
                        val id = entry.id ?: continue
                        pinnedIds += id
                        val name = savedNames.optString(entry.key, "")
                        if (name.isNotEmpty()) pinnedNames[id] = name
                    }
                }
                NodeController.submit("groups_overview") { groupsReply ->
                    val targets = mutableListOf<PagePassTarget>()
                    for (id in pinnedIds) targets += PagePassTarget(id, ChatModel.name(id, pinnedNames[id]), false)
                    if (groupsReply.optBoolean("ok")) {
                        val overview = groupsReply.optJSONObject("result")?.let { GroupsUse.parseOverview(it) }
                        for (group in overview?.groups.orEmpty()) {
                            if (group.ownerIsMember) targets += PagePassTarget(group.id,
                                group.name?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(group.id), true)
                        }
                    }
                    val sorted = targets.sortedWith(compareBy({ it.name.lowercase() }, { it.id }))
                    main.post { if (!activity.isFinishing && !activity.isDestroyed) done(sorted) }
                }
            }
        } else {
            NodeController.submit("groups_overview") { groupsReply ->
                val targets = mutableListOf<PagePassTarget>()
                if (groupsReply.optBoolean("ok")) {
                    val overview = groupsReply.optJSONObject("result")?.let { GroupsUse.parseOverview(it) }
                    for (group in overview?.groups.orEmpty()) {
                        if (group.ownerIsMember) targets += PagePassTarget(group.id,
                            group.name?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(group.id), true)
                    }
                }
                main.post { if (!activity.isFinishing && !activity.isDestroyed) done(targets.sortedBy { it.name.lowercase() }) }
            }
        }
    }

    fun choosePassOn(activity: Activity, targets: List<PagePassTarget>, onPick: (PagePassTarget) -> Unit) {
        val look = Look(activity)
        val texts = ResourcePageTexts(activity.resources)
        if (targets.isEmpty()) {
            AlertDialog.Builder(activity)
                .setTitle(R.string.pages_pass_on_title)
                .setMessage(R.string.pages_pass_on_empty)
                .setNegativeButton(R.string.pages_cancel, null)
                .show()
            return
        }
        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(8f), look.px(8f), look.px(8f), look.px(8f))
        }
        val dialog = AlertDialog.Builder(activity).setTitle(R.string.pages_pass_on_title)
            .setView(ScrollView(activity).apply { addView(column) })
            .setNegativeButton(R.string.pages_cancel, null)
            .create()
        for (target in targets) {
            val button = Button(activity).apply {
                text = target.name
                isAllCaps = false
                gravity = Gravity.START or Gravity.CENTER_VERTICAL
                minHeight = look.px(48f)
                minimumHeight = look.px(48f)
                setTextColor(look.ink)
                typeface = look.medium
                background = look.press(null)
                setOnClickListener { dialog.dismiss(); onPick(target) }
            }
            column.addView(button, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        dialog.show()
    }

    /** Report this page with the facts from page_report_text and the optional note; opens the mail sheet. */
    fun report(activity: Activity, item: PageItem, facts: String, senderName: String?) {
        val look = Look(activity)
        val note = EditText(activity).apply {
            id = R.id.pages_report_input
            hint = activity.getString(R.string.pages_report_prompt)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
            minLines = 2
            maxLines = 4
            setTextColor(look.ink)
            setHintTextColor(look.soft)
            protectInput(multiLine = true)
        }
        val texts = ResourcePageTexts(activity.resources)
        val safeFacts = facts.trim().ifEmpty { texts.text(PageMsg.REPORT_NO_FACTS) }
        val shownFacts = if (senderName.isNullOrBlank()) safeFacts else safeFacts + "\nFrom: $senderName"
        val cleanTitle = PageHtml.cleanLine(item.title, 80).ifEmpty { texts.text(PageMsg.PAGE_WORD) }
        val fromName = senderName?.let { PageHtml.cleanLine(it, 80) }?.takeIf { it.isNotEmpty() }
            ?: texts.text(PageMsg.YOU_WORD)
        val pageLine = look.label(15f, look.ink).apply {
            id = R.id.pages_report_page
            text = texts.text(PageMsg.REPORT_PAGE, cleanTitle)
        }
        val fromLine = look.label(15f, look.ink).apply {
            id = R.id.pages_report_from
            text = texts.text(PageMsg.REPORT_FROM, fromName)
        }
        val factsView = look.label(13.5f, look.soft).apply {
            id = R.id.pages_report_details
            text = shownFacts
            setLineSpacing(0f, 1.1f)
        }
        val detailsScroll = ScrollView(activity).apply {
            addView(factsView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            visibility = View.GONE
        }
        val whatSent = look.label(15f, look.live, look.semibold).apply {
            id = R.id.pages_report_what_sent
            text = texts.text(PageMsg.REPORT_WHAT_SENT)
            gravity = Gravity.CENTER_VERTICAL
            minHeight = look.px(48f)
            minimumHeight = look.px(48f)
            background = look.press(null)
            isClickable = true
            isFocusable = true
            speaksAsButton()
            setOnClickListener {
                val open = detailsScroll.visibility != View.VISIBLE
                detailsScroll.visibility = if (open) View.VISIBLE else View.GONE
            }
        }
        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(4f))
            addView(pageLine, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(fromLine, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(2f) })
            addView(whatSent, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(4f) })
            addView(detailsScroll, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(note, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = look.px(12f) })
        }
        AlertDialog.Builder(activity)
            .setTitle(R.string.pages_report_title)
            .setView(column)
            .setNegativeButton(R.string.pages_cancel, null)
            .setPositiveButton(R.string.pages_send_report) { _, _ ->
                val comment = note.text?.toString().orEmpty().trim()
                val body = buildString {
                    append(shownFacts)
                    if (comment.isNotEmpty()) append("\n\nWhat is wrong:\n").append(comment)
                }
                sendReportMail(activity, body)
            }
            .show()
    }

    private fun sendReportMail(activity: Activity, factsAndNote: String) {
        val body = factsAndNote + "\n\n" + Terms.reportDetails(null, BuildConfig.VERSION_NAME, android.os.Build.VERSION.RELEASE)
        val subject = activity.getString(R.string.report_subject)
        val spec = Terms.mailIntentSpec(subject, body)
        try {
            activity.startActivity(Intent(spec.action, Uri.parse(spec.dataUri))
                .addFlags(spec.flags)
                .putExtra(Intent.EXTRA_EMAIL, arrayOf(spec.email))
                .putExtra(Intent.EXTRA_SUBJECT, spec.subject)
                .putExtra(Intent.EXTRA_TEXT, spec.body))
        } catch (_: ActivityNotFoundException) {
            TermsDialogs(activity).noMail(null, body)
        } catch (_: Exception) {
            TermsDialogs(activity).noMail(null, body)
        }
    }

    fun block(
        activity: Activity, item: PageItem, senderName: String?, senderIsContact: Boolean, senderId: String,
        onChanged: () -> Unit,
    ) {
        val look = Look(activity)
        val texts = ResourcePageTexts(activity.resources)
        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(8f), look.px(8f), look.px(8f), look.px(8f))
        }
        val dialog = AlertDialog.Builder(activity).setTitle(R.string.pages_block_title)
            .setView(ScrollView(activity).apply { addView(column) })
            .setNegativeButton(R.string.pages_cancel, null)
            .create()
        fun option(id: Int, label: String, note: String, noteId: Int, run: () -> Unit) {
            val box = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(look.px(12f), look.px(8f), look.px(12f), look.px(10f))
                background = look.press(null)
                isClickable = true
                isFocusable = true
                setOnClickListener { dialog.dismiss(); run() }
            }
            val title = look.label(16f, look.ink, look.medium).apply {
                this.id = id
                text = label
                setPadding(0, look.px(4f), 0, look.px(2f))
            }
            val words = look.label(13.5f, look.soft).apply {
                this.id = noteId
                text = note
                setLineSpacing(0f, 1.05f)
            }
            box.addView(title)
            box.addView(words)
            column.addView(box, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        option(R.id.pages_block_author, texts.text(PageMsg.BLOCK_THIS_AUTHOR),
            texts.text(PageMsg.BLOCK_THIS_AUTHOR_NOTE), R.id.pages_block_author_note) {
            worker.execute {
                val ok = try { PageNodeHolder.node().block(item.pageKey) } catch (_: Exception) { false }
                val error = PageNodeHolder.node().lastError()
                main.post {
                    if (activity.isFinishing || activity.isDestroyed) return@post
                    Toast.makeText(activity, if (ok) texts.text(PageMsg.BLOCK_DONE) else PageModel.errorText(error, texts), Toast.LENGTH_LONG).show()
                    if (ok) {
                        PageBlockedAuthors.save(activity, item.pageKey, item.title, item.name)
                        NodeController.pageDeleted(item.pageKey)
                        onChanged()
                    }
                }
            }
        }
        if (senderIsContact && !senderName.isNullOrBlank()) {
            option(R.id.pages_block_contact, texts.text(PageMsg.BLOCK_CONTACT, PageModel.shorten(senderName)),
                texts.text(PageMsg.BLOCK_CONTACT_NOTE), R.id.pages_block_contact_note) {
                worker.execute {
                    val reply = try {
                        val future = NodeController.submit("contact_block", JSONObject().put("contact", senderId))
                        future.get(30, java.util.concurrent.TimeUnit.SECONDS)
                    } catch (_: Exception) { null }
                    val ok = reply?.optBoolean("ok") == true
                    main.post {
                        if (activity.isFinishing || activity.isDestroyed) return@post
                        val words = if (ok) ContactBlocks.blockResultSummary(reply!!.optJSONObject("result") ?: JSONObject())
                        else PageModel.errorText(reply?.optString("error"), texts)
                        Toast.makeText(activity, words, Toast.LENGTH_LONG).show()
                        if (ok) onChanged()
                    }
                }
            }
        }
        dialog.show()
    }

    /** "Not sent to: …" with Try again, for the failed list of page_publish and page_take_down. */
    fun notSentDialog(
        activity: Activity, failed: List<PageFailed>, extraNames: Map<String, String>,
        onTryAgain: () -> Unit, onCancel: () -> Unit = {},
    ) {
        val texts = ResourcePageTexts(activity.resources)
        val names = HashMap<String, String>()
        try { names.putAll(ContactNames.read(activity)) } catch (_: Exception) {}
        names.putAll(extraNames)
        AlertDialog.Builder(activity)
            .setTitle(R.string.pages_not_sent_title)
            .setMessage(PageModel.failedLine(failed, names, texts))
            .setNegativeButton(R.string.pages_cancel) { _, _ -> onCancel() }
            .setPositiveButton(R.string.pages_try_again) { _, _ -> onTryAgain() }
            .show()
    }

    fun confirmDelete(activity: Activity, item: PageItem, onDeleted: () -> Unit) {
        val texts = ResourcePageTexts(activity.resources)
        AlertDialog.Builder(activity)
            .setTitle(R.string.pages_delete_ask_title)
            .setMessage(R.string.pages_delete_ask_body)
            .setNegativeButton(R.string.pages_cancel, null)
            .setPositiveButton(R.string.pages_delete) { _, _ ->
                worker.execute {
                    val result = try { PageNodeHolder.node().delete(item.pageKey, item.label) } catch (_: Exception) { null }
                    val error = PageNodeHolder.node().lastError()
                    main.post {
                        if (activity.isFinishing || activity.isDestroyed) return@post
                        Toast.makeText(activity, if (result != null) texts.text(PageMsg.DELETE_DONE) else PageModel.errorText(error, texts), Toast.LENGTH_SHORT).show()
                        if (result != null) {
                            NodeController.pageDeleted(item.pageKey, item.label)
                            onDeleted()
                        }
                    }
                }
            }
            .show()
    }
}

/** Launch helpers for the editor and the locked viewer. */
internal object PageFlow {
    const val REQUEST_EDITOR = 0x506B // "Pk"
    const val REQUEST_VIEWER = 0x506C // "Pv"
    const val REQUEST_PICK_HTML = 0x506D
    const val REQUEST_PICK_PICTURE = 0x506F

    fun openEditor(activity: Activity, contactId: String, group: Boolean, chatName: String?) {
        activity.startActivityForResult(Intent(activity, PageEditorActivity::class.java)
            .putExtra(PageEditorActivity.EXTRA_CONTACT, contactId)
            .putExtra(PageEditorActivity.EXTRA_GROUP, group)
            .putExtra(PageEditorActivity.EXTRA_CHAT_NAME, chatName), REQUEST_EDITOR)
    }

    fun viewerIntent(activity: Activity, item: PageItem, read: PageRead, shared: Boolean = item.shared,
                     dateLine: String? = null): Intent {
        val texts = ResourcePageTexts(activity.resources)
        val page = item.copy(
            title = read.title, name = read.name, own = read.own, claim = read.claim,
            claimContact = read.claimContact, gone = read.gone,
            version = read.version, publishMs = read.publishMs, endMs = read.endMs, size = read.size,
            conflict = read.conflict, blocked = read.blocked, shared = shared,
        )
        val lines = PageModel.authorLines(page, texts)
        val intent = Intent(activity, PageViewerActivity::class.java)
            .putExtra(PageViewerActivity.EXTRA_TITLE, read.title)
            .putExtra(PageViewerActivity.EXTRA_AUTHOR, lines.primary)
            .putExtra(PageViewerActivity.EXTRA_GONE, read.gone)
            .putExtra(PageViewerActivity.EXTRA_OWN, read.own)
            .putExtra(PageViewerActivity.EXTRA_PREVIEW, false)
            .putExtra(PageViewerActivity.EXTRA_UPDATES, true)
            .putExtra(PageViewerActivity.EXTRA_CONFLICT, read.conflict)
            .putExtra(PageViewerActivity.EXTRA_SHARED, shared)
        if (!lines.passed.isNullOrEmpty()) intent.putExtra(PageViewerActivity.EXTRA_PASSED, lines.passed)
        val date = dateLine ?: if (read.publishMs > 0) PageModel.publishedLine(read.publishMs, texts) else null
        if (date != null) intent.putExtra(PageViewerActivity.EXTRA_DATE, date)
        PageModel.endsLine(read.endMs, texts)?.let { intent.putExtra(PageViewerActivity.EXTRA_END, it) }
        if (!read.gone && read.html != null) intent.putExtra(PageViewerActivity.EXTRA_HTML, read.html)
        return intent
    }

    fun openViewer(activity: Activity, item: PageItem, read: PageRead) {
        activity.startActivityForResult(viewerIntent(activity, item, read), REQUEST_VIEWER)
    }
}
