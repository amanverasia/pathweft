package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.format.DateFormat
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.time.ZoneId
import java.util.Locale
import java.util.concurrent.Executors

/**
 * "Pages by <name>" (E-148 V): opens a contact's published pages from the Pages row on their screen.
 * Opening asks for the list (page_visit without a label); tapping a row opens the newest copy at once, an
 * older copy with "there is a newer version, not here yet", and asks for a copy that is not on this phone,
 * which opens by itself while this screen is still open. While a page loads, page_shelf is read once a
 * second. Nothing here is a chat bubble, notification, badge or sound.
 */
class PersonPagesActivity : Activity() {
    companion object {
        const val EXTRA_CONTACT = "contact"
        const val EXTRA_NAME = "name"
        private const val REQUEST_VIEWER = 0x5081
        private const val POLL_MS = 1000L
    }

    private lateinit var look: Look
    private lateinit var head: PersonHead
    private lateinit var topView: TextView
    private lateinit var askAgain: TextView
    private lateinit var problemView: TextView
    private lateinit var emptyView: TextView
    private lateinit var rowsBox: LinearLayout
    private val texts by lazy { ResourcePageTexts(resources) }
    private val handler = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "person-pages-screen").apply { isDaemon = true }
    }

    private lateinit var contact: String
    private lateinit var name: String
    private var generation = 0
    private var front = false
    private var startedOnce = false
    private var shelf: PageShelf? = null
    private var readingShelf = false
    private var loadAgain = false
    private var pendingLabel: String? = null

    private var viewerItem: PageItem? = null
    private var viewerOpen = false
    private var viewerPageKey: String? = null
    private var viewerLabel: String? = null
    private var viewerDateLine: String? = null
    private var viewerSentVersion = 0L
    private var viewerSentGone = false
    private var viewerUpdateBusy = false
    private var viewerUpdateAgain = false

    private val tick = object : Runnable {
        override fun run() {
            if (!front) return
            if (shouldPoll()) loadShelf()
            handler.postDelayed(this, POLL_MS)
        }
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        contact = intent.getStringExtra(EXTRA_CONTACT).orEmpty()
        if (contact.isEmpty()) { finish(); return }
        val rawName = intent.getStringExtra(EXTRA_NAME)?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(contact)
        name = PageHtml.cleanLine(rawName, 80)
        look = Look(this)
        head = PersonHead(this, look, back = { finish() }, more = null)
        head.title.text = getString(R.string.pages_by_title, name)
        topView = look.label(17.5f, look.ink, look.semibold).apply {
            id = R.id.pages_by_top
            setLineSpacing(0f, 1.05f)
            setPadding(look.px(20f), look.px(14f), look.px(20f), look.px(4f))
        }
        askAgain = look.label(16f, look.live, look.semibold).apply {
            id = R.id.pages_by_ask_again
            text = getString(R.string.pages_ask_again)
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(48f)
            minimumWidth = look.px(48f)
            setPadding(look.px(20f), 0, look.px(20f), 0)
            background = look.press(null)
            isClickable = true
            isFocusable = true
            speaksAsButton()
            visibility = View.GONE
            setOnClickListener { askAgainTapped() }
        }
        problemView = look.label(14.5f, look.wait, look.semibold).apply {
            id = R.id.pages_by_problem
            setLineSpacing(0f, 1.05f)
            setPadding(look.px(20f), look.px(6f), look.px(20f), look.px(6f))
            visibility = View.GONE
        }
        emptyView = look.label(15.5f, look.soft).apply {
            id = R.id.pages_by_empty
            setLineSpacing(0f, 1.15f)
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
            visibility = View.GONE
        }
        rowsBox = LinearLayout(this).apply {
            id = R.id.pages_by_rows
            orientation = LinearLayout.VERTICAL
        }
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(topView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(askAgain, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            addView(problemView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(emptyView, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(rowsBox, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            setPadding(0, 0, 0, look.px(24f))
        }
        setScreen(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(head, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(ScrollView(this@PersonPagesActivity).apply { addView(column) },
                LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        })
    }

    override fun onResume() {
        super.onResume()
        if (!::look.isInitialized) return
        generation++
        front = true
        readingShelf = false
        NodeController.pagesChangedListener = {
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (viewerOpen) checkViewerUpdate() else loadShelf(force = true)
            }
        }
        if (!startedOnce) {
            startedOnce = true
            askList()
        }
        loadShelf(force = true)
        handler.removeCallbacks(tick)
        handler.postDelayed(tick, POLL_MS)
        render()
    }

    override fun onPause() {
        front = false
        generation++
        handler.removeCallbacks(tick)
        if (!viewerOpen) NodeController.pagesChangedListener = null
        super.onPause()
    }

    override fun onDestroy() {
        handler.removeCallbacks(tick)
        NodeController.pagesChangedListener = null
        worker.shutdownNow()
        super.onDestroy()
    }

    private fun times(): NetworkTimes =
        NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this))

    private fun shouldPoll(): Boolean {
        if (pendingLabel != null) return true
        val s = shelf ?: return false
        val ask = s.ask ?: return false
        val now = System.currentTimeMillis()
        // Keep one or two reads past the waiting time so the screen can show the no-answer line and Ask again.
        return ask.percent != null || (ask.problem == null &&
            now < ask.askedMs + PageModel.askTimeoutMs(ask.sent) + 2 * POLL_MS)
    }

    private fun loadShelf(force: Boolean = false) {
        if (readingShelf) {
            if (force) loadAgain = true
            return
        }
        readingShelf = true
        val seq = generation
        worker.execute {
            val next = try { PageNodeHolder.node().shelf(contact) } catch (_: Exception) { null }
            runOnUiThread {
                if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
                readingShelf = false
                if (next != null) shelf = next
                render()
                if (front) maybeAutoOpen()
                if (loadAgain) { loadAgain = false; loadShelf() }
            }
        }
    }

    private fun render() {
        val now = System.currentTimeMillis()
        val t = times()
        val top = PageModel.shelfTopLine(shelf, name, now, t, texts)
        topView.text = top.text
        askAgain.visibility = if (top.askAgain) View.VISIBLE else View.GONE
        val problem = PageModel.shelfProblemText(shelf, name, texts)
        if (problem == null) {
            problemView.text = ""
            problemView.visibility = View.GONE
        } else {
            problemView.text = problem
            problemView.visibility = View.VISIBLE
        }
        val empty = PageModel.shelfEmptyText(shelf, name, texts)
        if (empty == null) {
            emptyView.text = ""
            emptyView.visibility = View.GONE
        } else {
            emptyView.text = empty
            emptyView.visibility = View.VISIBLE
        }
        rowsBox.removeAllViews()
        for (view in PageModel.shelfRows(shelf, name, now, t, texts)) rowsBox.addView(buildRow(view))
    }

    private fun buildRow(view: PageShelfRowView): View {
        val box = LinearLayout(this).apply {
            id = R.id.pages_by_row
            orientation = LinearLayout.VERTICAL
            minimumHeight = look.px(56f)
            setPadding(look.px(20f), look.px(10f), look.px(20f), look.px(10f))
            background = look.press(null)
            isClickable = true
            isFocusable = true
            speaksAsButton()
            contentDescription = listOfNotNull(view.title, view.dateLine, view.statusLine).joinToString(", ")
            setOnClickListener { onRowTapped(view.row) }
        }
        box.addView(look.label(17f, look.ink, look.semibold).apply {
            id = R.id.pages_by_row_title
            text = view.title
            setLineSpacing(0f, 1.05f)
        }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        box.addView(look.label(13.5f, look.soft).apply {
            id = R.id.pages_by_row_date
            text = view.dateLine
            setPadding(0, look.px(2f), 0, 0)
        }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val status = view.statusLine
        if (!status.isNullOrEmpty()) {
            val taken = view.row.gone
            box.addView(look.label(13.5f, if (taken) look.wait else look.soft,
                if (taken) look.semibold else look.text).apply {
                id = R.id.pages_by_row_status
                text = status
                setLineSpacing(0f, 1.05f)
                setPadding(0, look.px(2f), 0, 0)
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        return box
    }

    private fun askList() {
        worker.execute {
            val node = PageNodeHolder.node()
            val visit = try { node.visit(contact, null) } catch (_: Exception) { null }
            val error = node.lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (visit == null && !error.isNullOrBlank()) {
                    Toast.makeText(this@PersonPagesActivity, PageModel.errorText(error, texts), Toast.LENGTH_LONG).show()
                }
                if (front) loadShelf(force = true)
            }
        }
    }

    private fun askAgainTapped() {
        askList()
    }

    private fun visitPage(label: String) {
        worker.execute {
            val node = PageNodeHolder.node()
            val visit = try { node.visit(contact, label) } catch (_: Exception) { null }
            val error = node.lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (visit == null && !error.isNullOrBlank()) {
                    Toast.makeText(this@PersonPagesActivity, PageModel.errorText(error, texts), Toast.LENGTH_LONG).show()
                }
                if (front) loadShelf(force = true)
            }
        }
    }

    private fun onRowTapped(row: PageShelfEntry) {
        val now = System.currentTimeMillis()
        val decision = PageModel.shelfTap(row, shelf, now, times(), texts)
        if (decision.open) {
            if (decision.ask) visitPage(row.label)
            openLiveRow(row, decision.dateLine)
        } else if (decision.ask) {
            pendingLabel = row.label
            visitPage(row.label)
            render()
        }
    }

    private fun openLiveRow(row: PageShelfEntry, dateLine: String) {
        if (row.gone) { openGoneRow(row, dateLine); return }
        val pageKey = shelf?.pageKey
        if (pageKey.isNullOrEmpty()) {
            Toast.makeText(this, PageModel.errorText("page_not_found", texts), Toast.LENGTH_LONG).show()
            return
        }
        worker.execute {
            val node = PageNodeHolder.node()
            val read = try { node.read(pageKey, row.label) } catch (_: Exception) { null }
            val error = node.lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (read == null || !read.present) {
                    Toast.makeText(this@PersonPagesActivity,
                        PageModel.errorText(error ?: "page_not_found", texts), Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                val item = pageItemFor(row, read, pageKey)
                viewerItem = item
                viewerPageKey = pageKey
                viewerLabel = row.label
                viewerDateLine = dateLine
                viewerSentVersion = read.version
                viewerSentGone = read.gone
                viewerOpen = true
                startActivityForResult(
                    PageFlow.viewerIntent(this@PersonPagesActivity, item, read, shared = false, dateLine = dateLine),
                    REQUEST_VIEWER,
                )
            }
        }
    }

    private fun openGoneRow(row: PageShelfEntry, dateLine: String) {
        val pageKey = shelf?.pageKey.orEmpty()
        val item = PageItem(
            id = "visit:$pageKey/${row.label}/v${row.version}", pageKey = pageKey, label = row.label,
            version = row.version, gone = true, mine = false, authorId = contact, peerName = name,
            title = row.title, name = "", publishMs = row.publishMs, endMs = row.endMs, size = 0,
            own = false, claim = "contact", claimContact = contact, claimName = name,
            state = "received", createdMs = row.publishMs, shared = false,
        )
        val read = PageRead(
            pageKey = pageKey, label = row.label, present = true, blocked = false, own = false, gone = true,
            version = row.version, publishMs = row.publishMs, endMs = row.endMs, title = row.title, name = "",
            size = 0, htmlSha256 = "", claim = "contact", claimContact = contact, conflict = false,
            header = null, html = null, pageRevision = shelf?.pageRevision ?: 0,
        )
        viewerItem = item
        viewerPageKey = pageKey
        viewerLabel = row.label
        viewerDateLine = dateLine
        viewerSentVersion = row.version
        viewerSentGone = true
        viewerOpen = true
        startActivityForResult(
            PageFlow.viewerIntent(this@PersonPagesActivity, item, read, shared = false, dateLine = dateLine),
            REQUEST_VIEWER,
        )
    }

    private fun pageItemFor(row: PageShelfEntry, read: PageRead, pageKey: String): PageItem {
        val claimedName = if (read.claim == "contact" && read.claimContact == contact) name else null
        return PageItem(
            id = "visit:$pageKey/${row.label}/${read.version}", pageKey = pageKey, label = row.label,
            version = read.version, gone = read.gone, mine = false, authorId = contact, peerName = name,
            title = read.title, name = read.name, publishMs = read.publishMs, endMs = read.endMs,
            size = read.size, own = read.own, claim = read.claim, claimContact = read.claimContact,
            claimName = claimedName, conflict = read.conflict, blocked = read.blocked,
            state = "received", createdMs = read.publishMs, shared = false,
        )
    }

    /** A page that had to be loaded opens by itself if this screen is still open when its copy arrives. */
    private fun maybeAutoOpen() {
        val label = pendingLabel ?: return
        val row = PageModel.shelfAutoOpen(shelf, label, front)
        if (row != null) {
            pendingLabel = null
            val decision = PageModel.shelfTap(row, shelf, System.currentTimeMillis(), times(), texts)
            openLiveRow(row, decision.dateLine)
            return
        }
        val ask = shelf?.ask
        if (ask != null && ask.label == label && ask.problem != null) pendingLabel = null
    }

    private fun checkViewerUpdate() {
        val key = viewerPageKey ?: return
        val label = viewerLabel ?: return
        if (viewerUpdateBusy) { viewerUpdateAgain = true; return }
        viewerUpdateBusy = true
        worker.execute {
            val read = try { PageNodeHolder.node().read(key, label) } catch (_: Exception) { null }
            runOnUiThread {
                if (isFinishing || isDestroyed) { viewerUpdateBusy = false; return@runOnUiThread }
                viewerUpdateBusy = false
                val current = viewerItem
                if (viewerOpen && viewerPageKey == key && viewerLabel == label && read != null && read.present && current != null) {
                    when (PageModel.openUpdate(viewerSentVersion, viewerSentGone, read)) {
                        PageModel.PageOpenUpdate.GONE, PageModel.PageOpenUpdate.NEW_VERSION -> {
                            val claimedName = if (read.claim == "contact" && read.claimContact == contact) name else null
                            val updated = current.copy(
                                version = read.version, gone = read.gone, title = read.title, name = read.name,
                                publishMs = read.publishMs, endMs = read.endMs, size = read.size, own = read.own,
                                claim = read.claim, claimContact = read.claimContact, claimName = claimedName,
                                conflict = read.conflict, blocked = read.blocked, createdMs = read.publishMs,
                            )
                            viewerItem = updated
                            viewerSentVersion = read.version
                            viewerSentGone = read.gone
                            val intent = PageFlow.viewerIntent(
                                this@PersonPagesActivity, updated, read, shared = false, dateLine = viewerDateLine,
                            ).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
                            startActivityForResult(intent, REQUEST_VIEWER)
                        }
                        PageModel.PageOpenUpdate.NONE -> Unit
                    }
                }
                if (viewerUpdateAgain) { viewerUpdateAgain = false; checkViewerUpdate() }
            }
        }
    }

    @Deprecated("Plain Activity result API; this app has no AndroidX dependency.")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        if (code != REQUEST_VIEWER) return
        viewerOpen = false
        NodeController.pagesChangedListener = null
        val action = data?.getStringExtra(PageViewerActivity.EXTRA_RESULT_ACTION)
        val item = viewerItem
        viewerItem = null
        viewerPageKey = null
        viewerLabel = null
        viewerDateLine = null
        viewerUpdateBusy = false
        viewerUpdateAgain = false
        when (action) {
            PageViewerActivity.ACTION_OPEN_LINK -> openPageLink(data?.getStringExtra(PageViewerActivity.EXTRA_LINK))
            PageViewerActivity.ACTION_REPORT -> item?.let { reportItem(it) }
            PageViewerActivity.ACTION_BLOCK -> item?.let { blockItem(it) }
            PageViewerActivity.ACTION_DELETE -> item?.let {
                PageDialogs.confirmDelete(this, it) { loadShelf(force = true) }
            }
            PageViewerActivity.ACTION_PASS_ON -> item?.let { passOn(it) }
            else -> loadShelf(force = true)
        }
    }

    private fun reportItem(item: PageItem) {
        worker.execute {
            val node = PageNodeHolder.node()
            val report = try { node.reportText(item.pageKey, item.label) } catch (_: Exception) { null }
            val error = node.lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (report == null) {
                    Toast.makeText(this@PersonPagesActivity,
                        PageModel.errorText(error ?: "page_not_found", texts), Toast.LENGTH_LONG).show()
                } else {
                    PageDialogs.report(this@PersonPagesActivity, item, report.text, name)
                }
            }
        }
    }

    private fun blockItem(item: PageItem) {
        PageDialogs.block(this, item, name, true, contact) {
            pendingLabel = null
            loadShelf(force = true)
        }
    }

    private fun passOn(item: PageItem) {
        PageDialogs.passTargets(this) { targets ->
            PageDialogs.choosePassOn(this, targets) { target ->
                worker.execute {
                    val node = PageNodeHolder.node()
                    val ok = try { node.send(item.pageKey, item.label, target.id, target.group) } catch (_: Exception) { false }
                    val error = node.lastError()
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        Toast.makeText(this@PersonPagesActivity,
                            if (ok) getString(R.string.pages_pass_on_done) else PageModel.errorText(error, texts),
                            Toast.LENGTH_LONG).show()
                    }
                }
            }
        }
    }

    private fun openPageLink(raw: String?) {
        val link = PageModel.parsePageLink(raw ?: return) ?: return
        worker.execute {
            val node = PageNodeHolder.node()
            val read = try { node.read(link.pageKey, link.label) } catch (_: Exception) { null }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (read == null || !read.present) {
                    Toast.makeText(this@PersonPagesActivity, R.string.pages_dont_have, Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                val claimedName = if (read.claim == "contact" && read.claimContact == contact) name else null
                val item = PageItem(
                    id = "link:${link.pageKey}/${link.label}", pageKey = link.pageKey, label = link.label,
                    version = read.version, gone = read.gone, mine = false, authorId = "", peerName = "",
                    title = read.title, name = read.name, publishMs = read.publishMs, endMs = read.endMs,
                    size = read.size, own = read.own, claim = read.claim, claimContact = read.claimContact,
                    claimName = claimedName, conflict = read.conflict, blocked = read.blocked,
                    state = "received", createdMs = read.publishMs, shared = false,
                )
                viewerItem = item
                viewerPageKey = link.pageKey
                viewerLabel = link.label
                viewerDateLine = null
                viewerSentVersion = read.version
                viewerSentGone = read.gone
                viewerOpen = true
                startActivityForResult(
                    PageFlow.viewerIntent(this@PersonPagesActivity, item, read, shared = false),
                    REQUEST_VIEWER,
                )
            }
        }
    }
}
