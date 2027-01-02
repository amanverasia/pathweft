package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Bundle
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.util.concurrent.Executors

/**
 * The Pages part of Settings: Your pages (E-148 V) with title, date and For all contacts / Only in chats /
 * Taken down, Make a page, and the note about who opened them; then space used, Delete all pages, and the
 * list of blocked page authors with Unblock.
 */
class PageSettingsActivity : Activity() {
    private lateinit var look: Look
    private lateinit var list: LinearLayout
    private val texts by lazy { ResourcePageTexts(resources) }
    private val worker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "page-settings-screen").apply { isDaemon = true }
    }
    private var generation = 0
    private var space: PageSpace? = null
    private var blocks: List<String> = emptyList()
    private var ownPages: List<PageListRow> = emptyList()
    private var loaded = false
    private var viewerItem: PageItem? = null

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        look = Look(this)
        val head = PersonHead(this, look, back = { finish() }, more = null)
        head.title.setText(R.string.settings_pages_row)
        list = LinearLayout(this).apply {
            id = R.id.pages_settings_list
            orientation = LinearLayout.VERTICAL
            setPadding(0, look.px(4f), 0, look.px(24f))
        }
        setScreen(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(head, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(ScrollView(this@PageSettingsActivity).apply { addView(list) },
                LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        })
    }

    override fun onResume() {
        super.onResume()
        generation++
        load()
    }

    override fun onPause() {
        generation++
        super.onPause()
    }

    override fun onDestroy() {
        worker.shutdownNow()
        super.onDestroy()
    }

    private fun load() {
        val seq = generation
        worker.execute {
            val node = PageNodeHolder.node()
            val spaceNow = try { node.space() } catch (_: Exception) { null }
            val blocksNow = try { node.blocks() ?: emptyList() } catch (_: Exception) { emptyList() }
            val ownNow = try { node.ownPages() ?: emptyList() } catch (_: Exception) { emptyList() }
            runOnUiThread {
                if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
                space = spaceNow
                blocks = blocksNow
                ownPages = ownNow
                loaded = true
                render()
            }
        }
    }

    private fun render() {
        list.removeAllViews()
        list.addView(section(getString(R.string.pages_your_pages), R.id.pages_settings_your_pages))
        for (row in ownPages) list.addView(ownPageRow(row))
        list.addView(rowButton(getString(R.string.pages_make_title), R.id.pages_settings_make, live = true) {
            startActivity(Intent(this@PageSettingsActivity, PageEditorActivity::class.java))
        })
        list.addView(rowText(getString(R.string.pages_no_visits_note), R.id.pages_settings_note))
        val spaceText = PageModel.spaceText(space?.used ?: 0L, texts)
        list.addView(rowText(spaceText, R.id.pages_settings_space))
        val delete = rowButton(getString(R.string.pages_delete_all), R.id.pages_settings_delete_all) { confirmDeleteAll() }
        list.addView(delete)
        list.addView(section(getString(R.string.pages_blocked_authors), View.NO_ID))
        val stored = PageBlockedAuthors.read(this)
        if (loaded && blocks.isEmpty()) {
            list.addView(rowText(getString(R.string.pages_no_blocked_authors), R.id.pages_settings_blocked))
        } else {
            for (key in blocks) {
                val label = PageBlockedAuthors.labelFrom(key, stored)
                val row = LinearLayout(this).apply {
                    orientation = LinearLayout.HORIZONTAL
                    gravity = Gravity.CENTER_VERTICAL
                    minimumHeight = look.px(56f)
                    setPadding(look.px(20f), look.px(6f), look.px(12f), look.px(6f))
                }
                val name = look.label(16.5f, look.ink, look.medium).apply {
                    text = label
                    setLineSpacing(0f, 1.05f)
                }
                row.addView(name, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
                val unblock = Button(this).apply {
                    id = R.id.pages_settings_unblock
                    text = getString(R.string.pages_unblock)
                    isAllCaps = false
                    minimumHeight = look.px(48f)
                    setTextColor(look.live)
                    typeface = look.semibold
                    background = look.press(null)
                    contentDescription = getString(R.string.pages_unblock) + ", " + label
                    setOnClickListener { unblockAuthor(key) }
                }
                row.addView(unblock, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
                list.addView(row)
            }
        }
    }

    private fun ownPageRow(row: PageListRow): View {
        val titleText = PageHtml.cleanLine(row.title, 80).ifEmpty { texts.text(PageMsg.PAGE_WORD) }
        val lineText = PageModel.ownPageLine(row.publishMs, row.gone, row.shared, texts)
        val box = LinearLayout(this).apply {
            id = R.id.pages_settings_own_row
            orientation = LinearLayout.VERTICAL
            minimumHeight = look.px(56f)
            setPadding(look.px(20f), look.px(8f), look.px(20f), look.px(8f))
            background = look.press(null)
            isClickable = true
            isFocusable = true
            speaksAsButton()
            contentDescription = titleText + ", " + lineText
            setOnClickListener { openOwnPage(row) }
        }
        box.addView(look.label(16.5f, look.ink, look.medium).apply {
            id = R.id.pages_settings_own_title
            text = titleText
            setLineSpacing(0f, 1.05f)
        }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        box.addView(look.label(13.5f, look.soft).apply {
            id = R.id.pages_settings_own_line
            text = lineText
            setLineSpacing(0f, 1.05f)
            setPadding(0, look.px(2f), 0, 0)
        }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        return box
    }

    private fun openOwnPage(row: PageListRow) {
        worker.execute {
            val node = PageNodeHolder.node()
            val read = try { node.read(row.pageKey, row.label) } catch (_: Exception) { null }
            val error = node.lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (read == null || !read.present) {
                    Toast.makeText(this@PageSettingsActivity,
                        PageModel.errorText(error ?: "page_not_found", texts), Toast.LENGTH_LONG).show()
                } else {
                    val item = PageItem(
                        id = "settings:${row.pageKey}/${row.label}", pageKey = row.pageKey, label = row.label,
                        version = read.version, gone = read.gone, mine = true, authorId = "", peerName = "",
                        title = read.title, name = read.name, publishMs = read.publishMs, endMs = read.endMs,
                        size = read.size, own = read.own, claim = read.claim, claimContact = read.claimContact,
                        conflict = read.conflict, blocked = read.blocked, state = "received",
                        createdMs = read.publishMs, shared = row.shared,
                    )
                    viewerItem = item
                    startActivityForResult(
                        PageFlow.viewerIntent(this@PageSettingsActivity, item, read, shared = row.shared),
                        PageFlow.REQUEST_VIEWER,
                    )
                }
            }
        }
    }

    @Deprecated("Plain Activity result API; this app has no AndroidX dependency.")
    override fun onActivityResult(code: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(code, resultCode, data)
        if (code == PageFlow.REQUEST_EDITOR) {
            if (resultCode == RESULT_OK) load()
            return
        }
        if (code != PageFlow.REQUEST_VIEWER) return
        val action = data?.getStringExtra(PageViewerActivity.EXTRA_RESULT_ACTION)
        val item = viewerItem
        viewerItem = null
        if (action == PageViewerActivity.ACTION_OPEN_LINK) {
            data?.getStringExtra(PageViewerActivity.EXTRA_LINK)?.let {
                Toast.makeText(this, R.string.pages_dont_have, Toast.LENGTH_LONG).show()
            }
            return
        }
        if (item == null || action == null) {
            load()
            return
        }
        when (action) {
            PageViewerActivity.ACTION_DELETE -> PageDialogs.confirmDelete(this, item) { load() }
            PageViewerActivity.ACTION_PASS_ON -> passOn(item)
            PageViewerActivity.ACTION_NEW_VERSION -> newVersion(item)
            PageViewerActivity.ACTION_TAKE_DOWN -> confirmTakeDown(item)
            PageViewerActivity.ACTION_SHARE -> sharePage(item, true)
            PageViewerActivity.ACTION_UNSHARE -> sharePage(item, false)
            else -> load()
        }
    }

    private fun sharePage(item: PageItem, on: Boolean) {
        worker.execute {
            val node = PageNodeHolder.node()
            val result = try { node.share(item.label, on) } catch (_: Exception) { null }
            val error = node.lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (result == null) {
                    Toast.makeText(this@PageSettingsActivity, PageModel.errorText(error, texts), Toast.LENGTH_LONG).show()
                }
                load()
            }
        }
    }

    private fun newVersion(item: PageItem) {
        worker.execute {
            val node = PageNodeHolder.node()
            val read = try { node.read(item.pageKey, item.label) } catch (_: Exception) { null }
            val error = node.lastError()
            val shared = try {
                node.ownPages()?.firstOrNull { it.pageKey == item.pageKey && it.label == item.label }?.shared
                    ?: item.shared
            } catch (_: Exception) { item.shared }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (read == null || !read.present) {
                    Toast.makeText(this@PageSettingsActivity,
                        PageModel.errorText(error ?: "page_not_found", texts), Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                startActivityForResult(Intent(this@PageSettingsActivity, PageEditorActivity::class.java)
                    .putExtra(PageEditorActivity.EXTRA_NEW_VERSION, true)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_PAGE_KEY, item.pageKey)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_LABEL, item.label)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_TITLE, read.title)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_NAME, read.name)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_SHARED, shared)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_HTML, String(read.html ?: ByteArray(0), Charsets.UTF_8)),
                    PageFlow.REQUEST_EDITOR)
            }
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
                        Toast.makeText(this@PageSettingsActivity,
                            if (ok) getString(R.string.pages_pass_on_done) else PageModel.errorText(error, texts),
                            Toast.LENGTH_LONG).show()
                    }
                }
            }
        }
    }

    private fun confirmTakeDown(item: PageItem) {
        if (isFinishing || isDestroyed) return
        AlertDialog.Builder(this)
            .setTitle(R.string.pages_take_down_title)
            .setMessage(R.string.pages_take_down_body)
            .setNegativeButton(R.string.pages_cancel, null)
            .setPositiveButton(R.string.pages_take_down) { _, _ -> takeDownNow(item) }
            .show()
    }

    private fun takeDownNow(item: PageItem) {
        worker.execute {
            val node = PageNodeHolder.node()
            val result = try { node.takeDown(item.label) } catch (_: Exception) { null }
            val error = node.lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (result == null) {
                    Toast.makeText(this@PageSettingsActivity, PageModel.errorText(error, texts), Toast.LENGTH_LONG).show()
                    return@runOnUiThread
                }
                load()
                if (result.failed.isNotEmpty()) {
                    PageDialogs.notSentDialog(this@PageSettingsActivity, result.failed, emptyMap(),
                        onTryAgain = { takeDownNow(item) })
                }
            }
        }
    }

    private fun rowText(text: String, id: Int): TextView = look.label(15.5f, look.soft).apply {
        this.id = id
        this.text = text
        setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(12f))
    }

    private fun section(text: String, id: Int): TextView = look.label(13.5f, look.soft, look.semibold).apply {
        this.id = id
        this.text = text
        setPadding(look.px(20f), look.px(18f), look.px(20f), look.px(4f))
    }

    private fun rowButton(text: String, id: Int, live: Boolean = false, run: () -> Unit): TextView =
        look.label(17.5f, if (live) look.live else look.ink, look.semibold).apply {
            this.id = id
            this.text = text
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = look.px(56f)
            setPadding(look.px(20f), 0, look.px(20f), 0)
            background = look.press(null)
            isClickable = true
            isFocusable = true
            speaksAsButton()
            setOnClickListener { run() }
        }

    private fun confirmDeleteAll() {
        if (isFinishing || isDestroyed) return
        val anyShared = ownPages.any { it.shared && !it.gone }
        AlertDialog.Builder(this)
            .setTitle(R.string.pages_delete_all)
            .setMessage(PageModel.deleteAllAsk(anyShared, texts))
            .setNegativeButton(R.string.pages_cancel, null)
            .setPositiveButton(R.string.pages_delete_all) { _, _ ->
                worker.execute {
                    val ok = try { PageNodeHolder.node().deleteAll() } catch (_: Exception) { false }
                    if (ok) runCatching { NodeController.pagesDeleted() }
                    runOnUiThread {
                        if (!isFinishing && !isDestroyed) Toast.makeText(
                            this@PageSettingsActivity,
                            if (ok) getString(R.string.pages_deleted_all) else getString(R.string.pages_could_not_delete),
                            Toast.LENGTH_LONG).show()
                        load()
                    }
                }
            }
            .show()
    }

    private fun unblockAuthor(pageKey: String) {
        worker.execute {
            val ok = try { PageNodeHolder.node().unblock(pageKey) } catch (_: Exception) { false }
            val error = PageNodeHolder.node().lastError()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (ok) {
                    PageBlockedAuthors.remove(this@PageSettingsActivity, pageKey)
                    load()
                } else {
                    Toast.makeText(this@PageSettingsActivity,
                        PageModel.errorText(error, texts), Toast.LENGTH_SHORT).show()
                }
            }
        }
    }
}
