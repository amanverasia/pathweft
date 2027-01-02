package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.os.Bundle
import android.view.Gravity
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.util.concurrent.Executors

/**
 * The Pages part of Settings (review L4): space used, Delete all pages, and the list of blocked page authors
 * with Unblock. A blocked author's label is the title or claimed name kept locally at blocking time, else the first
 * 8 characters of the page key.
 */
class PageSettingsActivity : Activity() {
    private lateinit var look: Look
    private lateinit var list: LinearLayout
    private val worker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "page-settings-screen").apply { isDaemon = true }
    }
    private var generation = 0
    private var space: PageSpace? = null
    private var blocks: List<String> = emptyList()
    private var loaded = false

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
            runOnUiThread {
                if (seq != generation || isFinishing || isDestroyed) return@runOnUiThread
                space = spaceNow
                blocks = blocksNow
                loaded = true
                render()
            }
        }
    }

    private fun render() {
        val texts = ResourcePageTexts(resources)
        list.removeAllViews()
        val spaceText = PageModel.spaceText(space?.used ?: 0L, texts)
        list.addView(rowText(spaceText, R.id.pages_settings_space))
        val stored = PageBlockedAuthors.read(this)
        val delete = rowButton(getString(R.string.pages_delete_all), R.id.pages_settings_delete_all) { confirmDeleteAll() }
        list.addView(delete)
        list.addView(section(getString(R.string.pages_blocked_authors)))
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

    private fun rowText(text: String, id: Int): TextView = look.label(15.5f, look.soft).apply {
        this.id = id
        this.text = text
        setPadding(look.px(20f), look.px(12f), look.px(20f), look.px(12f))
    }

    private fun section(text: String): TextView = look.label(13.5f, look.soft, look.semibold).apply {
        this.text = text
        setPadding(look.px(20f), look.px(18f), look.px(20f), look.px(4f))
    }

    private fun rowButton(text: String, id: Int, run: () -> Unit): TextView = look.label(17.5f, look.ink, look.semibold).apply {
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
        AlertDialog.Builder(this)
            .setTitle(R.string.pages_delete_all)
            .setMessage(R.string.pages_delete_all_ask)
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
                        PageModel.errorText(error, ResourcePageTexts(resources)), Toast.LENGTH_SHORT).show()
                }
            }
        }
    }
}
