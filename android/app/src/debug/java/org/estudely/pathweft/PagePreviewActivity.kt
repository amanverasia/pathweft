package org.estudely.pathweft

import android.app.Activity
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.Shader
import android.os.Bundle
import android.text.format.DateFormat
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.io.File
import java.time.ZoneId
import java.util.Locale

/** Debug only: the page screens and dialogs with [FakePageNode], for the owner's pictures (E-142). */
class PagePreviewActivity : Activity() {
    companion object {
        private const val REQUEST_LINKTEST = 0x7011
        const val SAMPLE_TITLE = "The Fern Bakery"
        const val SAMPLE_NAME = "Mira Sol"
        const val SAMPLE_TEXT = "Fresh bread and small cakes, baked each morning on Alder Lane.\n\nTuesday to Saturday, 7:30 to 15:00.\nSourdough loaves and cardamom buns.\nOrder a cake two days ahead.\n\nBring your own bag and say hello to Mira."
        val SAMPLE_HTML = ("<!doctype html><html><head><title>The Fern Bakery</title><style>" +
            "body{margin:0;background:#FDF3E4;color:#2E2A24;font-family:system-ui,sans-serif}" +
            "main{max-width:640px;margin:0 auto;padding:28px 22px}h1{font-size:30px;margin:0 0 6px;color:#6B3F1D}" +
            "p.lead{font-size:18px;line-height:1.5}.card{background:#fff;border-radius:16px;padding:16px 18px;margin:18px 0;border:1px solid #EBD6B9}" +
            "h2{font-size:18px;margin:0 0 8px}li{line-height:1.5}</style></head><body><main>" +
            "<h1>The Fern Bakery</h1><p class=\"lead\">Fresh bread and small cakes, baked each morning on Alder Lane.</p>" +
            "<div class=\"card\"><h2>This week</h2><ul><li>Tuesday to Saturday, 7:30 to 15:00</li>" +
            "<li>Sourdough loaves and cardamom buns</li><li>Order a cake two days ahead</li></ul></div>" +
            "<p>Bring your own bag and say hello to Mira.</p></main></body></html>").toByteArray()
        val LINK_HTML = (String(SAMPLE_HTML).replace("</main>",
            "<p style=\"margin-top:18px\"><a href=\"https://www.example.com/find-us?from=page&amp;x=1\">Visit our website</a></p></main>")).toByteArray()
    }

    private lateinit var look: Look
    private lateinit var fake: FakePageNode

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        look = Look(this)
        fake = FakePageNode(pagesEnabled = true, selfId = "me", nowMs = System.currentTimeMillis())
        PageNodeHolder.useForTest(fake)
        val sample = fake.seedReceived("ali", false, "b2".repeat(32), "", SAMPLE_TITLE, SAMPLE_NAME,
            SAMPLE_HTML, authorId = "ali", claim = "contact", claimContact = "riya",
            publishMs = 1_798_761_600_000L, state = "received")
        fake.seedReceived("ali", false, "c3".repeat(32), "walk", "Saturday Walk", "Trek Club",
            SAMPLE_HTML, authorId = "sam", claim = "none", publishMs = 1_798_675_200_000L, state = "received")
        val own = fake.publish("", "My Corner", "Mira Sol", 0, SAMPLE_HTML, "ali", false)
        when (intent.getStringExtra("screen") ?: "hub") {
            "editor_write" -> {
                startActivity(Intent(this, PageEditorActivity::class.java)
                    .putExtra(PageEditorActivity.EXTRA_CONTACT, "ali")
                    .putExtra(PageEditorActivity.EXTRA_CHAT_NAME, "Ali")
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_NAME, SAMPLE_NAME)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_TITLE, SAMPLE_TITLE)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_TEXT, SAMPLE_TEXT))
                finish()
            }
            "editor_picture" -> {
                val extra = Intent(this, PageEditorActivity::class.java)
                    .putExtra(PageEditorActivity.EXTRA_CONTACT, "ali")
                    .putExtra(PageEditorActivity.EXTRA_CHAT_NAME, "Ali")
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_NAME, SAMPLE_NAME)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_TITLE, SAMPLE_TITLE)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_TEXT, SAMPLE_TEXT)
                samplePicture()?.let { extra.putExtra(PageEditorActivity.EXTRA_PREFILL_PICTURE, it) }
                startActivity(extra)
                finish()
            }
            "editor_html" -> {
                startActivity(Intent(this, PageEditorActivity::class.java)
                    .putExtra(PageEditorActivity.EXTRA_CONTACT, "ali")
                    .putExtra(PageEditorActivity.EXTRA_CHAT_NAME, "Ali")
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_NAME, SAMPLE_NAME)
                    .putExtra(PageEditorActivity.EXTRA_START_HTML, true)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_HTML, String(SAMPLE_HTML)))
                finish()
            }
            "viewer" -> {
                startActivity(Intent(this, PageViewerActivity::class.java)
                    .putExtra(PageViewerActivity.EXTRA_TITLE, SAMPLE_TITLE)
                    .putExtra(PageViewerActivity.EXTRA_AUTHOR, "By Riya, your contact")
                    .putExtra(PageViewerActivity.EXTRA_PASSED, "Passed on by Ali")
                    .putExtra(PageViewerActivity.EXTRA_DATE, "Published 1 January 2027")
                    .putExtra(PageViewerActivity.EXTRA_HTML, SAMPLE_HTML))
                finish()
            }
            "viewer_own" -> {
                startActivity(Intent(this, PageViewerActivity::class.java)
                    .putExtra(PageViewerActivity.EXTRA_TITLE, SAMPLE_TITLE)
                    .putExtra(PageViewerActivity.EXTRA_AUTHOR, getString(R.string.pages_by_you))
                    .putExtra(PageViewerActivity.EXTRA_DATE, "Published 1 January 2027")
                    .putExtra(PageViewerActivity.EXTRA_OWN, true)
                    .putExtra(PageViewerActivity.EXTRA_HTML, SAMPLE_HTML))
                finish()
            }
            "viewer_gone" -> {
                startActivity(Intent(this, PageViewerActivity::class.java)
                    .putExtra(PageViewerActivity.EXTRA_TITLE, SAMPLE_TITLE)
                    .putExtra(PageViewerActivity.EXTRA_AUTHOR, "By Riya, your contact")
                    .putExtra(PageViewerActivity.EXTRA_PASSED, "Passed on by Ali")
                    .putExtra(PageViewerActivity.EXTRA_DATE, "Published 1 January 2027")
                    .putExtra(PageViewerActivity.EXTRA_GONE, true))
                finish()
            }
            "preview" -> {
                startActivity(Intent(this, PageViewerActivity::class.java)
                    .putExtra(PageViewerActivity.EXTRA_TITLE, SAMPLE_TITLE)
                    .putExtra(PageViewerActivity.EXTRA_AUTHOR, getString(R.string.pages_by_you))
                    .putExtra(PageViewerActivity.EXTRA_PREVIEW, true)
                    .putExtra(PageViewerActivity.EXTRA_HTML, SAMPLE_HTML))
                finish()
            }
            "bubble" -> showBubbles()
            "composer" -> showBubbles()
            "link" -> {
                startActivity(Intent(this, PageViewerActivity::class.java)
                    .putExtra(PageViewerActivity.EXTRA_TITLE, SAMPLE_TITLE)
                    .putExtra(PageViewerActivity.EXTRA_AUTHOR, "By Riya, your contact")
                    .putExtra(PageViewerActivity.EXTRA_PASSED, "Passed on by Ali")
                    .putExtra(PageViewerActivity.EXTRA_DATE, "Published 1 January 2027")
                    .putExtra(PageViewerActivity.EXTRA_HTML, LINK_HTML))
                finish()
            }
            "linktest" -> {
                val bytes = try { File(filesDir, "link_test.html").readBytes() } catch (_: Exception) { SAMPLE_HTML }
                setContentView(LinearLayout(this).apply { setBackgroundColor(look.ground) })
                startActivityForResult(Intent(this, PageViewerActivity::class.java)
                    .putExtra(PageViewerActivity.EXTRA_TITLE, "Link test")
                    .putExtra(PageViewerActivity.EXTRA_AUTHOR, "By Riya, your contact")
                    .putExtra(PageViewerActivity.EXTRA_DATE, "Published 1 January 2027")
                    .putExtra(PageViewerActivity.EXTRA_HTML, bytes), REQUEST_LINKTEST)
            }
            "list" -> showList()
            "report" -> {
                setContentView(LinearLayout(this).apply { setBackgroundColor(look.ground) })
                PageDialogs.report(this, sample, "Page: $SAMPLE_TITLE\nClaimed author name: $SAMPLE_NAME\n" +
                    "Page key: ${"b2".repeat(32)}\nLabel: (home)\nVersion: 1\nClaim: contact", "Ali")
            }
            "block" -> {
                setContentView(LinearLayout(this).apply { setBackgroundColor(look.ground) })
                PageDialogs.block(this, sample, "Ali", true, "ali") { }
            }
            "passon" -> {
                setContentView(LinearLayout(this).apply { setBackgroundColor(look.ground) })
                PageDialogs.choosePassOn(this, listOf(
                    PagePassTarget("ali", "Ali", false), PagePassTarget("jo", "Jo", false),
                    PagePassTarget("t1", "Trek Club", true), PagePassTarget("t2", "Book Circle", true),
                    PagePassTarget("m1", "Mira", false),
                )) { }
            }
            "settings" -> { startActivity(Intent(this, SettingsPlaceActivity::class.java)); finish() }
            "editor_chat" -> {
                startActivity(Intent(this, PageEditorActivity::class.java)
                    .putExtra(PageEditorActivity.EXTRA_CONTACT, "ali")
                    .putExtra(PageEditorActivity.EXTRA_CHAT_NAME, "Ali")
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_NAME, SAMPLE_NAME)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_TITLE, SAMPLE_TITLE)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_TEXT, SAMPLE_TEXT))
                finish()
            }
            "editor_no_chat" -> {
                startActivity(Intent(this, PageEditorActivity::class.java)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_NAME, SAMPLE_NAME)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_TITLE, SAMPLE_TITLE)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_TEXT, SAMPLE_TEXT))
                finish()
            }
            "editor_new_version_shared" -> {
                val page = own ?: fake.publish("", "My Corner", "Mira Sol", 0, SAMPLE_HTML, "ali", false)!!
                fake.share(page.label, true)
                startActivity(Intent(this, PageEditorActivity::class.java)
                    .putExtra(PageEditorActivity.EXTRA_NEW_VERSION, true)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_PAGE_KEY, page.pageKey)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_LABEL, page.label)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_TITLE, "My Corner")
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_NAME, SAMPLE_NAME)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_SHARED, true)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_HTML, String(SAMPLE_HTML)))
                finish()
            }
            "editor_new_version" -> {
                val page = own ?: fake.publish("", "My Corner", "Mira Sol", 0, SAMPLE_HTML, "ali", false)!!
                startActivity(Intent(this, PageEditorActivity::class.java)
                    .putExtra(PageEditorActivity.EXTRA_NEW_VERSION, true)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_PAGE_KEY, page.pageKey)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_LABEL, page.label)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_TITLE, "My Corner")
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_NAME, SAMPLE_NAME)
                    .putExtra(PageEditorActivity.EXTRA_EXISTING_SHARED, false)
                    .putExtra(PageEditorActivity.EXTRA_PREFILL_HTML, String(SAMPLE_HTML)))
                finish()
            }
            "pages_by_newest" -> launchPagesBy("newest")
            "pages_by_asking" -> launchPagesBy("asking")
            "pages_by_waiting" -> launchPagesBy("waiting")
            "pages_by_no_answer" -> launchPagesBy("no_answer")
            "pages_by_never_heard" -> launchPagesBy("never_heard")
            "pages_by_empty" -> launchPagesBy("empty")
            "pages_by_problem" -> launchPagesBy("problem")
            "settings_pages" -> {
                val now = System.currentTimeMillis()
                val news = fake.publish("news", "January News", "Mira Sol", 0, SAMPLE_HTML, null, false, share = true)
                fake.publish("only", "Only for Ali", "Mira Sol", 0, SAMPLE_HTML, null, false, share = false)
                val old = fake.publish("old", "December News", "Mira Sol", 0, SAMPLE_HTML, null, false, share = true)
                fake.takeDown(old?.label ?: "old")
                @Suppress("UNUSED_VARIABLE") val newsPage = news
                @Suppress("UNUSED_VARIABLE") val at = now
                startActivity(Intent(this, PageSettingsActivity::class.java))
                finish()
            }
            "viewer_own_unshared" -> {
                startActivity(Intent(this, PageViewerActivity::class.java)
                    .putExtra(PageViewerActivity.EXTRA_TITLE, SAMPLE_TITLE)
                    .putExtra(PageViewerActivity.EXTRA_AUTHOR, getString(R.string.pages_by_you))
                    .putExtra(PageViewerActivity.EXTRA_DATE, "Published 2 January")
                    .putExtra(PageViewerActivity.EXTRA_OWN, true)
                    .putExtra(PageViewerActivity.EXTRA_UPDATES, true)
                    .putExtra(PageViewerActivity.EXTRA_SHARED, false)
                    .putExtra(PageViewerActivity.EXTRA_HTML, SAMPLE_HTML))
                finish()
            }
            "viewer_own_shared" -> {
                startActivity(Intent(this, PageViewerActivity::class.java)
                    .putExtra(PageViewerActivity.EXTRA_TITLE, SAMPLE_TITLE)
                    .putExtra(PageViewerActivity.EXTRA_AUTHOR, getString(R.string.pages_by_you))
                    .putExtra(PageViewerActivity.EXTRA_DATE, "Published 2 January")
                    .putExtra(PageViewerActivity.EXTRA_OWN, true)
                    .putExtra(PageViewerActivity.EXTRA_UPDATES, true)
                    .putExtra(PageViewerActivity.EXTRA_SHARED, true)
                    .putExtra(PageViewerActivity.EXTRA_HTML, SAMPLE_HTML))
                finish()
            }
            "person_pages_row" -> showPersonPagesRow("2")
            "person_pages_row_none" -> showPersonPagesRow("none")
            "person_pages_row_never" -> showPersonPagesRow("never")
            else -> showHub(sample)
        }
    }

    private fun seedMeeraShelf(mode: String) {
        val now = System.currentTimeMillis()
        val key = "d4".repeat(32)
        val published = now - 3_600_000L
        val pages = listOf(
            FakePageNode.FakeShelfPage("", "Meera’s Garden", 2, published),
            FakePageNode.FakeShelfPage("recipes", "Winter recipes", 5, published - 86_400_000L),
            FakePageNode.FakeShelfPage("walk", "Saturday Walk", 1, published - 172_800_000L),
            FakePageNode.FakeShelfPage("old", "Old News", 4, published - 259_200_000L, gone = true),
        )
        fake.seedReceived("meera", false, key, "", "Meera’s Garden", "Meera", SAMPLE_HTML,
            authorId = "meera", claim = "contact", claimContact = "meera", publishMs = published, version = 2)
        fake.seedReceived("meera", false, key, "recipes", "Winter recipes", "Meera", SAMPLE_HTML,
            authorId = "meera", claim = "contact", claimContact = "meera", publishMs = published - 86_400_000L, version = 3)
        val ask = when (mode) {
            "asking" -> PageShelfAsk(label = "walk", askedMs = now - 5_000, sent = "nearby", percent = 40)
            "waiting" -> PageShelfAsk(label = "walk", askedMs = now - 5_000, sent = "waiting")
            "no_answer" -> PageShelfAsk(label = null, askedMs = now - 120_000, sent = "internet")
            "never_heard" -> PageShelfAsk(label = null, askedMs = now - 120_000, sent = "nearby")
            "problem" -> PageShelfAsk(label = "walk", askedMs = now - 5_000, sent = "waiting", problem = "not_published")
            else -> null
        }
        val heard = when (mode) {
            "no_answer" -> now - 2 * 86_400_000L
            "never_heard" -> null
            else -> now - 120_000L
        }
        fake.seedShelf(
            "meera", key,
            when (mode) {
                "empty" -> emptyList()
                "never_heard" -> emptyList()
                else -> pages
            },
            heardMs = heard, ask = ask,
        )
    }

    private fun launchPagesBy(mode: String) {
        seedMeeraShelf(mode)
        startActivity(Intent(this, PersonPagesActivity::class.java)
            .putExtra(PersonPagesActivity.EXTRA_CONTACT, "meera")
            .putExtra(PersonPagesActivity.EXTRA_NAME, "Meera"))
        finish()
    }

    private fun showPersonPagesRow(mode: String) {
        val now = System.currentTimeMillis()
        when (mode) {
            "never" -> fake.seedShelf("meera", "d4".repeat(32), emptyList(), heardMs = null)
            "none" -> fake.seedShelf("meera", "d4".repeat(32), emptyList(), heardMs = now - 60_000)
            else -> {
                val key = "d4".repeat(32)
                fake.seedShelf("meera", key, listOf(
                    FakePageNode.FakeShelfPage("", "Meera’s Garden", 2, now - 3_600_000L),
                    FakePageNode.FakeShelfPage("recipes", "Winter recipes", 1, now - 86_400_000L),
                ), heardMs = now - 60_000)
            }
        }
        val shelf = fake.shelf("meera")
        val times = NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this))
        val input = PersonInput(
            id = "meera",
            known = PersonInput.Known("ab".repeat(32), "Meera", blocked = false),
            running = true,
            reply = PersonReply(now, PersonReply.Row(PersonReply.Path("bluetooth", 1, 1, now - 60_000), false, now - 30_000, 0)),
            nowMs = now, times = times, pages = shelf,
        )
        val screen = PersonModel.build(input, PersonResourceTexts(resources), ResourcePageTexts(resources))
        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            setPadding(0, 0, 0, look.px(24f))
        }
        val list = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val actions = object : PersonActions {
            override fun run(action: PersonAction) {}
            override fun setStrict(on: Boolean) {}
        }
        val rows = PersonRowList(list, look, actions)
        rows.show(screen.items.filter { it.key in setOf("status", "route", "write", "pages") })
        container.addView(list)
        val head = PersonHead(this, look, back = { finish() }, more = null)
        head.title.text = screen.title
        setScreen(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            addView(head, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            addView(ScrollView(this@PagePreviewActivity).apply { addView(container) },
                LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        })
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        @Suppress("DEPRECATION") super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQUEST_LINKTEST &&
            data?.getStringExtra(PageViewerActivity.EXTRA_RESULT_ACTION) == PageViewerActivity.ACTION_OPEN_LINK) {
            android.widget.Toast.makeText(this, R.string.pages_dont_have, android.widget.Toast.LENGTH_LONG).show()
        }
    }

    /** A clean sample JPEG for the editor picture picture (debug preview only). */
    private fun samplePicture(): ByteArray? {
        val bitmap = Bitmap.createBitmap(720, 420, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        val background = Paint().apply {
            shader = LinearGradient(0f, 0f, 720f, 420f, Color.rgb(253, 235, 221), Color.rgb(231, 243, 239),
                Shader.TileMode.CLAMP)
        }
        canvas.drawRect(0f, 0f, 720f, 420f, background)
        val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.rgb(107, 63, 29) }
        canvas.drawCircle(190f, 210f, 88f, paint)
        paint.color = Color.rgb(11, 48, 56)
        canvas.drawRoundRect(330f, 150f, 620f, 270f, 24f, 24f, paint)
        paint.color = Color.rgb(248, 250, 250)
        canvas.drawCircle(190f, 210f, 42f, paint)
        val result = PhotoPrep.encodeBitmap(bitmap)
        bitmap.recycle()
        return (result as? PhotoPrepResult.Ready)?.photo?.photoBytes
    }

    private fun showHub(sample: PageItem) {
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
            setPadding(look.px(16f), look.px(16f), look.px(16f), look.px(16f))
        }
        column.addView(look.label(20f, look.ink, look.bold).apply { text = "Page previews (test)" })
        for ((label, screen) in listOf(
            "Editor (write)" to "editor_write", "Editor (picture)" to "editor_picture",
            "Editor (HTML)" to "editor_html", "Viewer" to "viewer",
            "Viewer own" to "viewer_own", "Viewer gone" to "viewer_gone", "Preview" to "preview",
            "Chat list" to "list", "Chat bubbles" to "bubble", "Report" to "report", "Block" to "block",
            "Pass on" to "passon", "Settings" to "settings",
            "Editor from chat" to "editor_chat", "Editor without chat" to "editor_no_chat",
            "Editor new version (shared)" to "editor_new_version_shared",
            "Pages by (newest)" to "pages_by_newest", "Pages by (asking)" to "pages_by_asking",
            "Pages by (waiting)" to "pages_by_waiting", "Pages by (no answer)" to "pages_by_no_answer",
            "Pages by (never heard)" to "pages_by_never_heard", "Pages by (empty)" to "pages_by_empty",
            "Pages by (problem)" to "pages_by_problem", "Settings pages" to "settings_pages",
            "Viewer own unshared" to "viewer_own_unshared", "Viewer own shared" to "viewer_own_shared",
            "Person row Pages" to "person_pages_row", "Person row Pages none" to "person_pages_row_none",
            "Person row Pages never" to "person_pages_row_never",
        )) {
            column.addView(Button(this).apply {
                text = label; isAllCaps = false; minimumHeight = look.px(48f)
                setOnClickListener {
                    startActivity(Intent(this@PagePreviewActivity, PagePreviewActivity::class.java).putExtra("screen", screen))
                }
            }, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        setScreen(ScrollView(this).apply { addView(column) })
    }

    private fun showBubbles() {
        val now = System.currentTimeMillis()
        val pages = PageModel.enrich(fake.listChatPages("ali", false).orEmpty(), "ali", false, "Ali", mapOf("ali" to "Ali", "riya" to "Riya"), "me")
        val page = GroupChat.Page(listOf(
            GroupChat.Message("m1", "ali", now - 20_000, "Have a look at our bakery page!", true),
            GroupChat.Message("m2", "me", now - 10_000, "Lovely. I will pass it on.", true),
        ), older = null)
        val screen = ChatModel.build(ChatInput(
            id = "ali", group = false, name = "Ali", me = "me", names = mapOf("ali" to "Ali", "riya" to "Riya"), page = page,
            running = true, nowMs = now, times = ChatTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this)),
            internet = InternetModel(), photos = emptyList(), pages = pages,
        ), ResourceChatTexts(resources))
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
        }
        val header = ChatHeaderView(this, look)
        header.bind(screen.header)
        root.addView(header, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        root.addView(View(this).apply { setBackgroundColor(look.line) }, LinearLayout.LayoutParams(MATCH_PARENT, look.px(1f).coerceAtLeast(1)))
        val history = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(14f), look.px(10f), look.px(14f), look.px(12f))
        }
        val rows = ChatRows(history, look, ChatColors(this), object : ChatActions {
            override fun toggle(id: String) {}
            override fun report(about: String, id: String) {}
            override fun copy(text: String) {}
            override fun openLinks(id: String, links: List<LinkText.Link>) {}
            override fun retract(id: String) {}
            override fun page(older: Boolean) {}
            override fun earlier() {}
            override fun held() {}
            override fun reply(id: String, mine: Boolean) {}
            override fun react(id: String, mine: Boolean, emoji: Int) {}
            override fun reactions(id: String, mine: Boolean) {}
            override fun goOriginal(to: String, mine: Boolean) {}
        })
        rows.show(screen.items)
        val scroll = ScrollView(this).apply {
            isFillViewport = true
            addView(history, android.widget.FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
        root.addView(scroll, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        val write = ChatWriteBar(this, look)
        write.enable(true)
        write.input.hint = screen.hint
        PhotoButtons.show(write.photo, true)
        write.photo.setOnClickListener {
            showChatMenu(write.photo, look, listOf(
                Triple(R.id.pages_menu_photo, R.string.pages_option_photo) { },
                Triple(R.id.pages_menu_page, R.string.pages_option_page) { },
            ))
        }
        write.send.setOnClickListener { }
        root.addView(write, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        setScreen(root, keyboard = false)
    }

    private fun showList() {
        val now = System.currentTimeMillis()
        val rows = listOf(
            ChatInbox.Row(ChatKey("ali", false), "Ali", "Page: $SAMPLE_TITLE", now - 60_000, 1),
            ChatInbox.Row(ChatKey("g1", true), "Trek Club", "Page: Saturday Walk", now - 3_600_000, 0),
            ChatInbox.Row(ChatKey("jo", false), "Jo", "See you tomorrow at the market.", now - 7_200_000, 0, mine = true, confirmed = true),
        )
        val screen = ChatsModel.build(ChatsInput(
            running = true, snapshot = ChatInbox.Snapshot(rows, listOf("ali", "jo"), 0, false),
            names = mapOf("ali" to "Ali", "jo" to "Jo"), people = mapOf("ali" to true, "jo" to false),
            nowMs = now, times = NetworkTimes(ZoneId.systemDefault(), Locale.getDefault(), DateFormat.is24HourFormat(this)),
        ), ResourceChatsTexts(resources))
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(look.ground)
        }
        val heading = look.label(26f, look.ink, look.bold).apply {
            text = "Chats"
            letterSpacing = -0.03f
            setPadding(look.px(18f), look.px(16f), look.px(18f), look.px(8f))
        }
        root.addView(heading)
        val list = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(8f), 0, look.px(8f), look.px(16f))
        }
        val actions = object : ChatsActions {
            override fun open(chat: ChatKey, name: String) {}
            override fun run(action: ChatAction) {}
            override fun newGroup() {}
            override fun joinGroup() {}
        }
        ChatRowList(list, look, actions).show(screen.items.filterNot { it is ChatsItem.Actions })
        root.addView(ScrollView(this).apply { addView(list) }, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))
        setScreen(root)
    }
}
