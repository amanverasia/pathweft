package org.estudely.pathweft

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

/** The page texts really are the words in res/values/pages.xml. */
internal object PageXmlTexts : PageTexts {
    private val strings = HashMap<String, String>()
    init {
        for (file in listOf("pages.xml", "settings.xml")) {
            val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
                .parse(File("src/main/res/values/$file")).documentElement
            for (i in 0 until root.childNodes.length) {
                val node = root.childNodes.item(i) as? Element ?: continue
                if (node.tagName == "string") strings[node.getAttribute("name")] = node.textContent.replace("\\'", "'")
            }
        }
    }
    fun has(name: String) = name in strings
    fun raw(name: String) = strings[name]
    override fun text(id: PageMsg, vararg args: Any): String =
        String.format(Locale.ENGLISH, strings.getValue(PAGE_STRINGS.getValue(id).let { nameOf(it) }), *args)
    private fun nameOf(res: Int): String = R.string::class.java.fields.first { it.getInt(null) == res }.name
}

class PageModelTest {
    private val texts = PageXmlTexts
    private fun page(
        own: Boolean = false, claim: String = "none", claimContact: String? = null, claimName: String? = null,
        name: String = "Aman", mine: Boolean = false, peerName: String = "Ali", authorId: String = "ali",
        state: String = "received", reason: String? = null, gone: Boolean = false, progress: Int = 0,
        sentCount: Int = 0, recipientsTotal: Int = 0, title: String = "Hello", publishMs: Long = 1_769_000_000_000L,
        replaced: Boolean = false,
    ) = PageItem(
        id = "i1", pageKey = "a".repeat(64), label = "", version = 1, gone = gone, mine = mine, authorId = authorId,
        peerName = peerName, title = title, name = name, publishMs = publishMs, own = own, claim = claim,
        claimContact = claimContact, claimName = claimName, state = state, reason = reason, progress = progress,
        sentCount = sentCount, recipientsTotal = recipientsTotal, createdMs = publishMs, replaced = replaced,
    )

    // The texts.

    @Test fun everyPageTextHasItsResourceAndTheAgreedWords() {
        assertEquals(PageMsg.entries.toSet(), PAGE_STRINGS.keys)
        val resNames = R.string::class.java.fields.associate { it.getInt(null) to it.name }
        for ((id, resource) in PAGE_STRINGS) {
            val name = resNames[resource]
            assertNotNull(id.name, name)
            assertTrue(id.name + ": " + name, PageXmlTexts.has(name!!))
        }
        assertEquals("Your contacts see that it is yours. Others see the name you write here.",
            PageXmlTexts.raw("pages_name_note"))
        assertEquals("Block this author’s pages", PageXmlTexts.raw("pages_block_this_author"))
        assertEquals("You will not see any page by this author on this phone. The person is not told.",
            PageXmlTexts.raw("pages_block_this_author_note"))
        assertEquals("This page says it was made in the future. Check your phone’s clock.",
            PageXmlTexts.raw("pages_status_future"))
        assertEquals("This page is too large. The largest page is 64 KB.", PageXmlTexts.raw("pages_too_large"))
        assertEquals("About %1\$d KB. Largest page: 64 KB.", PageXmlTexts.raw("pages_size"))
        assertEquals("Calls itself ‘%1\$s’, not checked", PageXmlTexts.raw("pages_calls_itself"))
        assertEquals("Calls itself nothing, not checked", PageXmlTexts.raw("pages_calls_itself_nothing"))
        assertEquals("By %1\$s, your contact", PageXmlTexts.raw("pages_by_contact"))
        assertEquals("By you, your page", PageXmlTexts.raw("pages_by_you"))
        assertEquals("Passed on by %1\$s", PageXmlTexts.raw("pages_passed_on_by"))
        assertEquals("Page · %1\$s", PageXmlTexts.raw("pages_date"))
        assertEquals("Report this page", PageXmlTexts.raw("pages_report_title"))
        assertEquals("Page: %1\u0024s", PageXmlTexts.raw("pages_report_page"))
        assertEquals("From: %1\u0024s", PageXmlTexts.raw("pages_report_from"))
        assertEquals("What is sent", PageXmlTexts.raw("pages_report_what_sent"))
        assertEquals("Add a picture", PageXmlTexts.raw("pages_add_picture"))
        assertEquals("Remove", PageXmlTexts.raw("pages_remove_picture"))
        assertEquals("The text is too long with this picture. Shorten the text or remove the picture.",
            PageXmlTexts.raw("pages_text_too_long_picture"))
        assertEquals("What is wrong? (you can leave this empty)", PageXmlTexts.raw("pages_report_prompt"))
        assertEquals("Send report", PageXmlTexts.raw("pages_send_report"))
    }

    @Test fun pageTextsFormatAsTheDesignSays() {
        assertEquals("About 2 KB. Largest page: 64 KB.", PageModel.sizeLine(1400, texts))
        assertEquals("Page · 1 Jan 2027", PageModel.pageDateLine(1_798_761_600_000L, texts,
            Locale.ENGLISH, java.time.ZoneOffset.UTC))
        assertEquals("Published 1 Jan 2027", PageModel.publishedLine(1_798_761_600_000L, texts,
            Locale.ENGLISH, java.time.ZoneOffset.UTC))
        assertEquals("Ends 2 Jan 2027", PageModel.endsLine(1_798_761_600_000L + 86_400_000L, texts,
            Locale.ENGLISH, java.time.ZoneOffset.UTC))
        assertNull(PageModel.endsLine(0, texts, Locale.ENGLISH, java.time.ZoneOffset.UTC))
    }

    // Decisions 7 and 8.

    @Test fun claimedNameAllowListAcceptsAllTheRealNames() {
        for (name in listOf("Aman", "अमन वर्मा", "O'Brien", "Trek Club 7", "Ana-María", "ஆனந்த்", "محمد", "李雷", "Zoë", "রিয়া", "ਗੁਰਪ੍ਰੀਤ")) {
            assertTrue(name, PageModel.nameAllowed(name))
        }
        assertTrue("empty name allowed", PageModel.nameAllowed(""))
    }

    @Test fun claimedNameAllowListRefusesEveryFakeName() {
        val refused = listOf(
            "aman\u2024esdy\u2024cc", "aman\uFF0Eesdy\uFF0Ecc", "aman\u00B7esdy\u00B7cc", "aman\u3002esdy\u3002cc",
            "aman\u0970esdy\u0970cc", "aman\u0964esdy", "aman\uFF20esdy", "aman\u2215menu",
            "Aman \u221A", "Aman \uD83D\uDD35", "Aman \uD83D\uDDF9", "Aman \u2612", "Aman \uD83D\uDEE1",
            "Aman \uD83C\uDD65", "Aman \u24E5", "Aman \u272A", "Aman\u202Ex", "A\u200Bman",
            "Aman\u2028By Riya", "Riya\u2019, your contact", "\"Riya, your contact\"" + " ".repeat(40) + "x",
            "Aman Aman" + " ".repeat(2) + "x", " Aman", "Aman ", "Aman  Aman", "Aman, Riya", "Aman/Riya",
            "a".repeat(65),
        )
        for (name in refused) assertFalse(name, PageModel.nameAllowed(name))
    }

    @Test fun titleAllowsCheckMarksAndRefusesControlsAndInvisibleCharacters() {
        assertTrue(PageModel.titleAllowed("Packing list ✅"))
        assertTrue(PageModel.titleAllowed("Hello"))
        assertTrue(PageModel.titleAllowed("a".repeat(80)))
        assertFalse(PageModel.titleAllowed(""))
        assertFalse(PageModel.titleAllowed("   "))
        assertFalse(PageModel.titleAllowed("a".repeat(81)))
        for (bad in listOf("a\u0000b", "a\nb", "a\u007Fb", "a\u202Eb", "a\u200Bb", "a\u2028b", "a\uFEFFb", "a\u00ADb")) {
            assertFalse(bad.map { it.code }.toString(), PageModel.titleAllowed(bad))
        }
    }

    @Test fun twoNewPagesNeverShareALabel() {
        val seen = HashSet<String>()
        repeat(200) {
            val label = PageModel.newLabel()
            assertEquals(16, label.length)
            assertTrue(label, Regex("^[a-z0-9]{16}$").matches(label))
            assertTrue("duplicate label $label", seen.add(label))
        }
        assertTrue(PageModel.newLabel() != PageModel.newLabel())
    }

    @Test fun newVersionAndTakeDownUseTheLabelOfExactlyThatPage() {
        val fake = FakePageNode()
        val labelA = PageModel.newLabel()
        val labelB = PageModel.newLabel()
        assertTrue(labelA != labelB)
        val a = fake.publish(labelA, "Shop A", "Mira", 0, "<p>a1</p>".toByteArray(), "ali", false)!!
        val b = fake.publish(labelB, "Shop B", "Mira", 0, "<p>b1</p>".toByteArray(), "ali", false)!!
        assertEquals(labelA, a.label)
        assertEquals(labelB, b.label)
        val beforeA = fake.read(a.pageKey, labelA)!!
        val b1 = fake.read(b.pageKey, labelB)!!
        // New version of B with no chat: only B gets a new version/bubble; A stays as it was.
        val b2 = fake.publish(labelB, "Shop B", "Mira", 0, "<p>b2</p>".toByteArray(), null, false)!!
        assertEquals(labelB, b2.label)
        assertTrue(b2.version > b1.version)
        assertEquals(beforeA.version, fake.read(a.pageKey, labelA)!!.version)
        assertTrue("<p>a1</p>".toByteArray().contentEquals(fake.read(a.pageKey, labelA)!!.html!!))
        val itemsB = fake.listChatPages("ali", false)!!.filter { it.label == labelB }
        assertTrue(itemsB.any { it.version == b2.version && !it.replaced })
        assertTrue(itemsB.any { it.version == b1.version && it.replaced })
        assertTrue(fake.listChatPages("ali", false)!!.filter { it.label == labelA }.all { it.version == beforeA.version && !it.replaced })
        // Take down B only: A remains live and readable.
        val gone = fake.takeDown(labelB)!!
        assertEquals(labelB, gone.label)
        assertTrue(fake.read(b.pageKey, labelB)!!.gone)
        val stillA = fake.read(a.pageKey, labelA)!!
        assertFalse(stillA.gone)
        assertEquals(beforeA.version, stillA.version)
        assertTrue(stillA.html != null)
        // The editor note is the agreed sentence.
        assertEquals("Goes to everyone you sent this page to.", PageXmlTexts.raw("pages_new_version_note"))
        val editor = File("src/main/java/org/estudely/pathweft/PageEditorActivity.kt").readText()
        assertTrue(editor.contains("PageMsg.NEW_VERSION_NOTE"))
        assertTrue(editor.contains("if (newVersion) existingLabel else (newPageLabel ?: PageModel.newLabel()"))
    }

    @Test fun labelsFollowTheContractRule() {
        for (good in listOf("", "a", "home", "a-b", "a".repeat(32), "0", "abc123")) assertTrue(good, PageModel.labelAllowed(good))
        for (bad in listOf("Home", "-a", "a-", "a".repeat(33), "a b", "a/b", "é", "a_b")) assertFalse(bad, PageModel.labelAllowed(bad))
    }

    // Made HTML.

    @Test fun madeHtmlEscapesTitleTextAndKeepsLinesAndColour() {
        val html = String(PageModel.madeHtml("A <B> & \"C\"", "line1\nline2 <script>x</script>", "#E7F3EF"), Charsets.UTF_8)
        assertTrue(html.contains("<title>A &lt;B&gt; &amp; &quot;C&quot;</title>"))
        assertTrue(html.contains("<h1>A &lt;B&gt; &amp; &quot;C&quot;</h1>"))
        assertTrue(html.contains("line1<br>line2 &lt;script&gt;x&lt;/script&gt;"))
        assertTrue(html.contains("background:#E7F3EF"))
        assertFalse(html.contains("<script"))
        assertTrue(html.startsWith("<!doctype html>"))
    }

    @Test fun madeHtmlWithPictureShowsItAboveTheTextAsDataUrlAndFitsTheLimit() {
        val jpeg = ByteArray(300) { (it % 251).toByte() }
        val html = String(PageModel.madeHtml("Shop", "Hello", "#E7F3EF", jpeg), Charsets.UTF_8)
        assertTrue(html.contains("data:image/jpeg;base64,"))
        val img = html.indexOf("<img src=\"data:image/jpeg;base64,")
        val p = html.indexOf("<p>Hello</p>")
        val h1 = html.indexOf("</h1>")
        assertTrue(h1 in 1 until img)
        assertTrue(img < p)
        assertFalse(html.contains("<script"))
        val budget = PageModel.pictureBudget("Shop", "Hello", "#E7F3EF", PageModel.HTML_LIMIT)
        assertTrue(budget > 0)
        assertTrue(PageModel.madeHtml("Shop", "Hello", "#E7F3EF", ByteArray(budget)).size <= PageModel.HTML_LIMIT)
        assertTrue(PageModel.madeHtml("Shop", "Hello", "#E7F3EF", ByteArray(budget + 1)).size > PageModel.HTML_LIMIT)
        val aim = PageModel.pictureBudget("Shop", "Hello", "#E7F3EF", PageModel.PICTURE_AIM_BYTES)
        assertTrue(aim > 0)
        assertTrue(PageModel.madeHtml("Shop", "Hello", "#E7F3EF", ByteArray(aim)).size <= PageModel.PICTURE_AIM_BYTES)
        assertEquals(0, PageModel.pictureBudget("Shop", "x".repeat(PageModel.HTML_LIMIT), "#E7F3EF", PageModel.HTML_LIMIT))
    }

    @Test fun madeHtmlUsesOnlyThePaletteAndNeverZeroLength() {
        val html = String(PageModel.madeHtml("Hello", "", "javascript:alert(1)"), Charsets.UTF_8)
        assertTrue(html.contains("background:${PageModel.COLOURS.first()}"))
        assertTrue(PageModel.madeHtml("Hello", "", PageModel.COLOURS[2]).isNotEmpty())
    }

    @Test fun sizeLimitsAreExact() {
        assertNull(PageModel.tooLarge(0, texts))
        assertNull(PageModel.tooLarge(PageModel.HTML_LIMIT, texts))
        assertEquals("This page is too large. The largest page is 64 KB.", PageModel.tooLarge(PageModel.HTML_LIMIT + 1, texts))
        assertTrue(PageModel.labelAllowed(""))
    }

    // Author lines.

    @Test fun authorLinesFollowTheBarRules() {
        assertEquals(PageAuthorLines("By you, your page", null), PageModel.authorLines(page(own = true, mine = true), texts))
        assertEquals("Open this address in your browser?", PageXmlTexts.raw("pages_open_title"))
        assertEquals("Open", PageXmlTexts.raw("pages_open_button"))
        assertEquals("You don't have this page yet.", PageXmlTexts.raw("pages_dont_have"))
        assertEquals("Add photo or page", PageXmlTexts.raw("pages_add_media"))
        assertEquals("Photo", PageXmlTexts.raw("pages_option_photo"))
        assertEquals("Page", PageXmlTexts.raw("pages_option_page"))
        assertEquals(PageAuthorLines("By Riya, your contact", null),
            PageModel.authorLines(page(claim = "contact", claimContact = "ali", claimName = "Riya", authorId = "ali"), texts))
        assertEquals(PageAuthorLines("By Riya, your contact", "Passed on by Ali"),
            PageModel.authorLines(page(claim = "contact", claimContact = "bob", claimName = "Riya", authorId = "ali", peerName = "Ali"), texts))
        assertEquals(PageAuthorLines("Calls itself ‘Aman’, not checked", "Passed on by Ali"),
            PageModel.authorLines(page(name = "Aman", peerName = "Ali"), texts))
        assertEquals(PageAuthorLines("Calls itself nothing, not checked", "Passed on by Ali"),
            PageModel.authorLines(page(name = "", peerName = "Ali"), texts))
        assertEquals(PageAuthorLines("Calls itself ‘Aman’, not checked", "Passed on by you"),
            PageModel.authorLines(page(name = "Aman", mine = true, own = false, authorId = "me"), texts))
    }

    @Test fun viewerAuthorLineUsesTheSavedName() {
        val contact = "a".repeat(64)
        val read = PageModel.parseRead(JSONObject()
            .put("page_key", "b".repeat(64)).put("label", "").put("present", true).put("own", false)
            .put("gone", false).put("version", 1).put("publish_ms", 1000).put("title", "Shop")
            .put("name", "Mira Sol").put("claim", "contact").put("claim_contact", contact)
            .put("claim_name", "Engine Name").put("conflict", false).put("header", "")
            .put("html", "PGgxPlNob3A8L2gxPg=="))
        val base = PageItem(
            id = "i1", pageKey = read.pageKey, label = "", version = 1, gone = false, mine = false,
            authorId = contact, title = read.title, name = read.name, publishMs = read.publishMs,
            own = read.own, claim = read.claim, claimContact = read.claimContact,
        )
        // Viewer: the app resolves claim_contact to its own saved contact name, never the engine's claim_name.
        val viewerItem = PageModel.enrich(listOf(base), contact, false, "Ali",
            mapOf(contact to "Riya"), "me").single()
            .copy(title = read.title, name = read.name, own = read.own, claim = read.claim,
                claimContact = read.claimContact)
        assertEquals("By Riya, your contact", PageModel.authorLines(viewerItem, texts).primary)
        // Bubble: the same saved name, not the engine's.
        val anna = "c".repeat(64)
        val screen = ChatModel.build(ChatInput(
            id = contact, group = false, name = "Ali", me = "me", names = mapOf(contact to "Riya"),
            page = GroupChat.Page(emptyList(), older = null), running = true, nowMs = 3000,
            times = ChatTimes(java.time.ZoneId.of("UTC"), Locale.ENGLISH, true),
            internet = InternetModel(), pages = listOf(base.copy(publishMs = 1500, createdMs = 1500)),
        ), ChatXmlTexts)
        val bubble = (screen.items.filterIsInstance<ChatItem.SitePage>().single()).item
        assertEquals("By Riya, your contact", PageModel.authorLines(bubble, texts).primary)
        // A contact without a pairing record (not in the app's names) falls back to the claimed name.
        val noPair = PageModel.enrich(listOf(base), contact, false, "Ali", emptyMap(), "me").single()
        assertEquals("Calls itself ‘Mira Sol’, not checked", PageModel.authorLines(noPair, texts).primary)
        // A removed contact is no longer among the saved names and falls back too.
        val removed = PageModel.enrich(listOf(base), contact, false, SavedMessages.shortId(contact), emptyMap(), "me").single()
        assertEquals("Calls itself ‘Mira Sol’, not checked", PageModel.authorLines(removed, texts).primary)
    }

    @Test fun longNameIsShortenedButNotEmptyIsNeverCutOff() {
        val long = "A".repeat(64)
        val lines = PageModel.authorLines(page(name = long, peerName = "Ali"), texts)
        assertTrue(lines.primary.startsWith("Calls itself ‘"))
        assertTrue(lines.primary.endsWith("…’, not checked"))
        assertTrue(lines.primary.length < "Calls itself ‘$long’, not checked".length)
        assertTrue(lines.primary.contains("not checked"))
    }

    // Statuses.

    @Test fun statusLinesCoverEveryContractState() {
        fun status(item: PageItem) = PageModel.statusLine(item, texts)
        assertEquals("waits until you are near each other", status(page(mine = true, own = true, state = "waiting")))
        assertEquals("sending 40%", status(page(mine = true, own = true, state = "sending", progress = 40)))
        assertEquals("delivered", status(page(mine = true, own = true, state = "sent")))
        assertEquals("delivered to 2 of 3", status(page(mine = true, own = true, state = "sent", sentCount = 2, recipientsTotal = 3)))
        assertEquals("not sent: no room on Ali’s phone", status(page(mine = true, own = true, state = "failed", reason = "no_room", peerName = "Ali")))
        assertEquals("not sent after 7 days", status(page(mine = true, own = true, state = "failed", reason = "expired")))
        assertEquals("not sent", status(page(mine = true, own = true, state = "failed", reason = "refused")))
        assertEquals("", status(page(mine = false, state = "received")))
        assertEquals("receiving 30%", status(page(mine = false, state = "receiving", progress = 30)))
        assertEquals("paused: Ali is out of reach", status(page(mine = false, state = "paused", peerName = "Ali")))
        assertEquals("Page could not be received. Ask Ali to send it again.",
            status(page(mine = false, state = "failed", reason = "gave_up", peerName = "Ali")))
        assertEquals("Page could not be received", status(page(mine = false, state = "failed", reason = "broken")))
        assertEquals("This page says it was made in the future. Check your phone’s clock.",
            status(page(mine = false, state = "failed", reason = "page_future")))
        assertEquals("Taken down by its author.", status(page(gone = true)))
        assertEquals("Replaced by a newer version", status(page(replaced = true)))
    }

    /** The line under an own page as its bubble shows it: the photo words, over the internet too. */
    @Test fun ownPageLineNeverAsksPhonesToMeetWhileTheInternetCarriesIt() {
        fun line(state: String = "waiting", store: String? = null, on: Boolean = false, group: Boolean = false,
                 sent: Int = 0, total: Int = 1) = PhotoModel.statusLine(PageModel.pageItemToPhotoForStatus(
            page(mine = true, own = true, state = state, sentCount = sent, recipientsTotal = total)
                .copy(store = store, internetOn = on, group = group)), PhotoXmlTexts)
        assertEquals("waits until you are near each other", line())
        assertEquals("waits to send", line(on = true))
        assertEquals("sending over the internet", line(store = "uploading", on = true))
        assertEquals("waiting for Ali’s phone", line(store = "stored", on = true))
        assertEquals("waiting for Ali’s phone", line(store = "stored"))
        assertEquals("delivered", line(state = "sent", sent = 1))
        // A group: no single phone is named, and who has it already counts.
        assertEquals("waits to send", line(store = "stored", group = true, total = 2))
        assertEquals("delivered to 1 of 2", line(store = "stored", on = true, group = true, sent = 1, total = 2))
        assertEquals("delivered to 1 of 2", line(group = true, sent = 1, total = 2))
    }

    /** The name must reach the line through the same steps as on the phone: enrich, then the chat's own naming. */
    @Test fun ownPageWaitsForTheNamedPhoneAndAGroupNamesNone() {
        val ali = "c".repeat(64)
        fun line(group: Boolean, viaChat: Boolean): String {
            val own = page(mine = true, own = true, state = "waiting", authorId = "me", peerName = "")
                .copy(store = "stored", internetOn = true, group = group, publishMs = 1500, createdMs = 1500)
            val named = PageModel.enrich(listOf(own), ali, group, "Ali", emptyMap(), "me").single()
            val shown = if (!viaChat) named else ChatModel.build(ChatInput(
                id = ali, group = group, name = "Ali", me = "me", names = emptyMap(),
                page = GroupChat.Page(emptyList(), older = null), running = true, nowMs = 3000,
                times = ChatTimes(java.time.ZoneId.of("UTC"), Locale.ENGLISH, true),
                internet = InternetModel(), pages = listOf(named),
            ), ChatXmlTexts).items.filterIsInstance<ChatItem.SitePage>().single().item
            assertEquals("By you, your page", PageModel.authorLines(shown, texts).primary)
            return PhotoModel.statusLine(PageModel.pageItemToPhotoForStatus(shown), PhotoXmlTexts)
        }
        for (viaChat in listOf(false, true)) {
            assertEquals("waiting for Ali’s phone", line(group = false, viaChat = viaChat))
            assertEquals("waits to send", line(group = true, viaChat = viaChat))
        }
    }

    /** Delivery moves the item revision only; the page list must reload for it too. */
    @Test fun chatRevisionMovesWithDeliveryNotOnlyWithThePage() {
        var pages = 5L; var items = 7L
        val node = object : JsonPageNode() {
            override fun answer(command: String, payload: JSONObject): JSONObject = JSONObject().put("ok", true).put("result",
                JSONObject().put("revision", if (command == "item_revision") items else pages))
        }
        val first = node.revision()
        assertEquals(first, node.revision())
        items++
        val second = node.revision()
        assertTrue(first != second)
        pages++
        assertTrue(second != node.revision())
    }

    // Errors and previews.

    @Test fun everyContractErrorMapsToPlainFixedTextAndNeverTheRawCode() {
        val known = mapOf(
            "page_bad_request: x" to "Pathweft could not make this page.",
            "page_bad_label: x" to "This page link is not valid.",
            "page_bad_title: x" to "Write a title of up to 80 bytes, without invisible characters.",
            "page_bad_name: x" to "Use letters, marks, digits, single spaces, hyphen or apostrophe only, up to 64 bytes.",
            "page_too_large: x" to "This page is too large. The largest page is 64 KB.",
            "page_bad_header: x" to "This page is damaged and cannot be opened.",
            "page_bad_signature: x" to "This page is damaged and cannot be opened.",
            "page_unknown_version: x" to "Pathweft on this phone is too old to open this page.",
            "page_from_future: x" to "This page says it was made in the future. Check your phone’s clock.",
            "page_conflict: x" to "Another version of this page arrived at the same time. Pathweft kept the first one.",
            "page_space_full: x" to "Page space is full. Delete pages in Settings.",
            "page_not_found: x" to "This page is not on this phone.",
            "page_not_own: x" to "You can only change pages you made.",
            "page_gone: x" to "This page was taken down by its author.",
            "page_blocked: x" to "You blocked this author’s pages.",
            "page_bad_chat: x" to "This chat is not available for pages.",
            "page_storage: x" to "Pathweft could not save the page on this phone.",
            "page_key_damaged: x" to "Pathweft cannot make or take down pages because the page key on this phone is damaged.",
            "item_queue_full: x" to "Too many pages are waiting to send. Wait or delete some.",
            "item_space_full: x" to "Page space is full. Delete pages in Settings.",
            "item_timeout" to "Pathweft did not hear back in time.",
            "item_not_found: x" to "This page cannot be sent here.",
            "node is stopped" to "Start the network first.",
            "unknown field `foo`" to "This version of the network does not know pages yet.",
            "something else" to "Pathweft could not do that.",
        )
        val generic = texts.text(PageMsg.ERROR_GENERIC)
        for ((code, shown) in known) {
            val out = PageModel.errorText(code, texts)
            assertEquals(code, shown, out)
            assertFalse(out, out.contains("page_") || out.contains("item_"))
            if (code != "something else") assertNotEquals("$code fell back to the generic text", generic, out)
        }
        assertNotNull(PageModel.errorText(null, texts))
    }

    @Test fun everyErrorCodeListedInTheContractHasItsOwnPlainText() {
        val line = File("../../docs/pages-design.md").readLines().first { it.startsWith("**Errors**") }
        val codes = Regex("`([^`]+)`").findAll(line).map { it.groupValues[1] }
            .filter { it.startsWith("page_") || it == "item_*" || it == "node is stopped" }.toList()
        assertTrue("page_key_damaged" in codes)
        val generic = texts.text(PageMsg.ERROR_GENERIC)
        for (raw in codes) {
            val code = when {
                raw == "node is stopped" -> raw
                raw == "item_*" -> "item_not_found: x"
                else -> "$raw: x"
            }
            val out = PageModel.errorText(code, texts)
            assertTrue("$raw has no text", out.isNotBlank())
            assertFalse("$raw shows the raw code", out.contains(raw.removeSuffix("*")))
            assertNotEquals("$raw fell back to the generic text", generic, out)
        }
    }

    @Test fun chatPreviewAndSpaceText() {
        assertEquals("Page: Hello world", PageModel.chatPreview("  Hello \n world ", texts))
        assertEquals("Page: Packing list ✅", PageModel.chatPreview("Packing list ✅", texts))
        assertEquals("Page", PageModel.chatPreview("   ", texts))
        assertEquals("Pages use 2 KB on this phone.", PageModel.spaceText(2048, texts))
        assertEquals("Pages use 0 B on this phone.", PageModel.spaceText(0, texts))
    }

    @Test fun chatListPreviewAndNotificationUseTheWordPageNeverContent() {
        assertEquals("Page", PageXmlTexts.raw("pages_page_word"))
        assertEquals("Page from %1\$s", PageXmlTexts.raw("pages_notice_from"))
        val result = JSONObject().put("last", JSONObject().put("kind", "page").put("title", "The Fern Bakery")
            .put("author", "ali").put("received_at_ms", 1000L)).put("incoming", org.json.JSONArray())
        val row = ChatInbox.row(ChatKey("ali", false), "Ali", result, "me", emptySet())
        assertEquals("Page: The Fern Bakery", row.preview)
        val untitled = JSONObject().put("last", JSONObject().put("kind", "page").put("title", "")
            .put("author", "ali").put("received_at_ms", 1000L)).put("incoming", org.json.JSONArray())
        assertEquals("Page", ChatInbox.row(ChatKey("ali", false), "Ali", untitled, "me", emptySet()).preview)
        val arrival = ChatInbox.arrivals(org.json.JSONArray().put(JSONObject().put("event", "item_received")
            .put("details", JSONObject().put("id", "i1").put("kind", "page").put("author", "ali")
                .put("contact", "ali").put("title", "The Fern Bakery"))))
        assertEquals("The Fern Bakery", arrival.items[ChatKey("ali", false)]!!.single().caption)
    }

    @Test fun pageArrivalPreviewUsesPageNeverCaptionContent() {
        val stored = PhotoArrivalStore.Stored("i1", "page", "ali", false, 1, "Secret title")
        assertEquals("Page: Secret title", PhotoEventWords.preview(stored, "Photo", "Voice message") { it })
        assertEquals("Page", PhotoEventWords.preview(stored.copy(caption = null), "Photo", "Voice message") { it })
    }

    // The fake node answers part C JSON.

    @Test fun fakeNodeFollowsTheContractEndToEnd() {
        val fake = FakePageNode()
        assertTrue(fake.supported())
        assertTrue("page" in fake.canSend("ali", false)!!.kinds)
        val html = "<!doctype html><h1>Hello</h1>".toByteArray()
        val published = fake.publish("", "Hello", "Aman", 0, html, "ali", false)!!
        assertEquals(64, published.pageKey.length)
        assertTrue(published.pageKey.all { it in "0123456789abcdef" })
        assertEquals(html.size, published.size)
        assertEquals(1, published.sent.size)
        assertFalse(published.sent.single().group)
        assertEquals("ali", published.sent.single().key)

        val read = fake.read(published.pageKey, "")!!
        assertTrue(read.present)
        assertTrue(read.own)
        assertFalse(read.gone)
        assertEquals("Hello", read.title)
        assertEquals("Aman", read.name)
        assertTrue(html.contentEquals(read.html!!))
        assertNotNull(read.header)

        val list = fake.listChatPages("ali", false)!!
        assertEquals(1, list.size)
        assertEquals("Hello", list.single().title)
        assertTrue(list.single().own)
        assertTrue(list.single().mine)
        assertEquals(published.pageKey, list.single().pageKey)

        val space = fake.space()!!
        assertEquals(html.size.toLong(), space.used)
        assertEquals(PageModel.SPACE_LIMIT, space.limit)
        assertEquals(1, space.count)

        val report = fake.reportText(published.pageKey, "")!!
        assertTrue(report.text.contains("Hello"))
        assertTrue(report.text.contains(published.pageKey))
        assertTrue(report.text.contains("Aman"))

        // A newer version is higher; the same label keeps its page key.
        val second = fake.publish("", "Hello 2", "Aman", 0, "<h1>2</h1>".toByteArray(), null, false)!!
        assertTrue(second.version > published.version)
        assertEquals(published.pageKey, second.pageKey)

        // Blocking is by author key and deletes every label of that key; blocks hold keys only.
        fake.publish("other", "Other", "", 0, "<p>x</p>".toByteArray(), null, false)
        assertTrue(fake.block(published.pageKey))
        assertEquals(listOf(published.pageKey), fake.blocks())
        val absent = fake.read(published.pageKey, "")!!
        assertFalse(absent.present)
        assertTrue(absent.blocked)
        assertNull(fake.read(published.pageKey, "other")?.takeIf { it.present })
        assertTrue(fake.unblock(published.pageKey))
        assertEquals(emptyList<String>(), fake.blocks())

        // Delete is one page (a count) and frees its bytes.
        val third = fake.publish("gone", "Third", "", 0, "<p>three</p>".toByteArray(), null, false)!!
        val deleted = fake.delete(third.pageKey, "gone")!!
        assertEquals(1, deleted.deleted)
        assertTrue(deleted.freed > 0)
        assertNull(fake.delete(third.pageKey, "gone"))
        assertEquals("page_not_found", fake.lastError()!!.substringBefore(":"))

        // Pass on: page_send creates a new bubble in the target chat.
        val own = fake.publish("", "Own", "", 0, "<p>own</p>".toByteArray(), "bob", true)!!
        assertTrue(fake.send(own.pageKey, "", "carol", false))
        assertEquals(1, fake.listChatPages("carol", false)!!.size)
        assertTrue("page" in fake.canSend("carol", false)!!.kinds)
    }

    @Test fun fakeNodeRefusesBadPublishAndAnswersContractErrors() {
        val fake = FakePageNode()
        assertNull(fake.publish("", "", "", 0, "x".toByteArray(), "ali", false))
        assertEquals("page_bad_title", fake.lastError()!!.substringBefore(":"))
        assertNull(fake.publish("", "T", "aman\u2024esdy", 0, "x".toByteArray(), "ali", false))
        assertEquals("page_bad_name", fake.lastError()!!.substringBefore(":"))
        assertNull(fake.publish("Bad", "T", "", 0, "x".toByteArray(), "ali", false))
        assertEquals("page_bad_label", fake.lastError()!!.substringBefore(":"))
        assertNull(fake.publish("", "T", "", 0, ByteArray(PageModel.HTML_LIMIT + 1), "ali", false))
        assertEquals("page_too_large", fake.lastError()!!.substringBefore(":"))
        // Both contact and group is a bad chat; end time before publish is a bad header.
        val reply = fake.answer("page_publish", JSONObject().put("title", "T").put("html", "eA==")
            .put("contact", "a").put("group", "b"))
        assertFalse(reply.optBoolean("ok"))
        assertEquals("page_bad_chat", reply.optString("error").substringBefore(":"))
        val endReply = fake.answer("page_publish", JSONObject().put("title", "T").put("html", "eA==").put("end_ms", 1))
        assertFalse(endReply.optBoolean("ok"))
        assertEquals("page_bad_header", endReply.optString("error").substringBefore(":"))
        // Unknown page.
        val missing = fake.answer("page_read", JSONObject().put("page_key", "b".repeat(64)).put("label", ""))
        assertTrue(missing.optBoolean("ok"))
        assertFalse(missing.getJSONObject("result").getBoolean("present"))
        assertFalse(fake.answer("nope", JSONObject()).optBoolean("ok"))
    }

    @Test fun fakeNodeSeededReceivedPageCarriesClaimAndItemRow() {
        val fake = FakePageNode()
        val item = fake.seedReceived("ali", false, "b".repeat(64), "", "Shop", "Riya",
            "<h1>Shop</h1>".toByteArray(), authorId = "ali", claim = "contact", claimContact = "ali")
        val read = fake.read("b".repeat(64), "")!!
        assertEquals("contact", read.claim)
        assertEquals("ali", read.claimContact)
        val rawRead = fake.answer("page_read", JSONObject().put("page_key", "b".repeat(64)).put("label", ""))
            .getJSONObject("result")
        assertFalse(rawRead.has("claim_name"))
        val named = PageModel.enrich(listOf(item), "ali", false, "Ali", mapOf("ali" to "Riya"), "me").single()
        assertEquals("By Riya, your contact", PageModel.authorLines(named, texts).primary)
        val list = fake.listChatPages("ali", false)!!
        assertEquals("Shop", list.single().title)
        assertEquals("Riya", list.single().name)
        val raw = fake.answer("item_list", JSONObject().put("contact", "ali")).getJSONObject("result")
            .getJSONArray("items").getJSONObject(0)
        assertEquals("page", raw.getString("kind"))
        assertEquals("Shop", item.title)
        assertEquals("b".repeat(64), raw.getString("page_key"))
        assertEquals("", raw.getString("label"))
        assertTrue(raw.getBoolean("gone") == false)
        // Page_blocks returns only page keys (decision 2).
        val blocks = fake.answer("page_blocks", JSONObject()).getJSONObject("result")
        assertEquals(0, blocks.getInt("total"))
    }

    @Test fun pageBubbleStandsInTimeOrderInAChatAndIsNamedForTheChat() {
        val anna = "1".repeat(64)
        val me = "9".repeat(64)
        val page = GroupChat.Page(listOf(GroupChat.Message("m1", anna, 2000, "Hello", true)), older = null)
        val item = PageItem(id = "p1", pageKey = "b".repeat(64), label = "", version = 1, gone = false, mine = false,
            authorId = anna, title = "The Fern Bakery", name = "Mira Sol", publishMs = 1500, claim = "none",
            state = "received", createdMs = 1500)
        val screen = ChatModel.build(ChatInput(
            id = anna, group = false, name = "Anna", me = me, names = mapOf(anna to "Anna"), page = page,
            running = true, nowMs = 3000, times = ChatTimes(java.time.ZoneId.of("UTC"), Locale.ENGLISH, true),
            internet = InternetModel(), pages = listOf(item),
        ), ChatXmlTexts)
        assertTrue(screen.items[0] is ChatItem.SitePage)
        val named = (screen.items[0] as ChatItem.SitePage).item
        assertEquals("Anna", named.peerName)
        assertEquals("Calls itself ‘Mira Sol’, not checked", PageModel.authorLines(named, texts).primary)
        assertEquals("Passed on by Anna", PageModel.authorLines(named, texts).passed)
        assertTrue(screen.items.any { it is ChatItem.Say })
    }

    @Test fun oneBubblePerPagePerSenderKeepsTheNewestRowInItsOwnPlace() {
        val ownKey = "a".repeat(64)
        val base = page(mine = false, authorId = "ali", state = "received")
        val v1 = base.copy(id = "r1", pageKey = ownKey, label = "l", version = 1, createdMs = 100, publishMs = 100)
        val v2 = base.copy(id = "r2", pageKey = ownKey, label = "l", version = 2, createdMs = 300, publishMs = 300)
        val passed = base.copy(id = "r3", pageKey = ownKey, label = "l", authorId = "bob", peerName = "Bob",
            version = 1, createdMs = 200, publishMs = 200)
        val other = base.copy(id = "r4", pageKey = "b".repeat(64), label = "", version = 1, createdMs = 250, publishMs = 250)
        // v1 (older row of the same page from Ali) is hidden; v2 stands at its own later place; Bob's passed-on copy is its own bubble.
        assertEquals(listOf("r3", "r4", "r2"), PageModel.visiblePages(listOf(v1, passed, other, v2)).map { it.id })
        // Same rule for own rows: only the newest version of one page stays.
        val own1 = v1.copy(id = "o1", mine = true, authorId = "me", own = true)
        val own2 = v2.copy(id = "o2", mine = true, authorId = "me", own = true)
        assertEquals(listOf("o2"), PageModel.visiblePages(listOf(own1, own2)).map { it.id })
        // A take-down row (gone) is the newest and hides the live versions before it.
        val gone = v2.copy(id = "r5", version = 3, gone = true, createdMs = 400, publishMs = 400)
        assertEquals(listOf("r5"), PageModel.visiblePages(listOf(v1, v2, gone)).map { it.id })
    }

    @Test fun bubblesOfPagesNoLongerOnThisPhoneAreHiddenUnlessStillOnTheirWay() {
        val received = page(state = "received").copy(id = "i1", present = false)
        assertTrue(PageModel.visiblePages(listOf(received)).isEmpty())
        val ownSent = page(mine = true, own = true, state = "sent").copy(id = "i2", present = false)
        assertTrue(PageModel.visiblePages(listOf(ownSent)).isEmpty())
        for (state in listOf("receiving", "waiting", "sending", "paused", "failed")) {
            val row = page(mine = state == "waiting" || state == "sending", state = state).copy(id = "s-$state", present = false)
            assertEquals("state $state stays visible", listOf("s-$state"), PageModel.visiblePages(listOf(row)).map { it.id })
        }
        // A page that comes again later (new version) shows again; an older deleted row stays hidden.
        val again = page(state = "received").copy(id = "i3", version = 2, createdMs = 500, publishMs = 500)
        assertEquals(listOf("i3"), PageModel.visiblePages(listOf(received, again)).map { it.id })
    }

    @Test fun deletingOneOwnPageHidesItsBubbleAndLeavesTheOtherPages() {
        val fake = FakePageNode()
        val one = fake.publish("one", "One", "Mira", 0, "<p>1</p>".toByteArray(), "ali", false)!!
        fake.publish("two", "Two", "Mira", 0, "<p>2</p>".toByteArray(), "ali", false)!!
        assertEquals(listOf("One", "Two"), PageModel.visiblePages(fake.listChatPages("ali", false)!!).map { it.title })
        assertTrue(fake.delete(one.pageKey, "one") != null)
        assertEquals(listOf("Two"), PageModel.visiblePages(fake.listChatPages("ali", false)!!).map { it.title })
        // The engine keeps the dropped row; a later new version of that page shows again.
        assertTrue(fake.listChatPages("ali", false)!!.any { it.label == "one" })
        fake.publish("one", "One again", "Mira", 0, "<p>1b</p>".toByteArray(), "ali", false)
        assertEquals(listOf("Two", "One again"), PageModel.visiblePages(fake.listChatPages("ali", false)!!).map { it.title })
        // Blocking an author hides all their bubbles in the same way.
        val blockedKey = "b".repeat(64)
        val received = fake.seedReceived("ali", false, blockedKey, "", "Blocked", "Bob",
            "<p>x</p>".toByteArray(), authorId = "ali")
        assertEquals(3, PageModel.visiblePages(fake.listChatPages("ali", false)!!).size)
        assertTrue(fake.block(blockedKey))
        assertEquals(2, PageModel.visiblePages(fake.listChatPages("ali", false)!!).size)
        assertTrue(PageModel.visiblePages(fake.listChatPages("ali", false)!!).none { it.pageKey == blockedKey })
        assertNotNull(received)
    }

    @Test fun chatListShowsOnePageRowPerSenderAndDropsDeletedPages() {
        val store = PhotoArrivalStore(FakePrefs())
        val key = ChatKey("ali", false)
        val pk = "a".repeat(64)
        store.record(key, PhotoArrivalStore.Stored("p1", "page", "ali", false, 100, "Old", pk, ""))
        store.record(key, PhotoArrivalStore.Stored("p2", "page", "ali", false, 200, "New", pk, ""))
        store.markSeen(key, setOf("p1"))
        val first = store.summaries { _, _ -> PhotoArrivalStore.PageFacts(true, "Title from node") }.getValue(key)
        assertEquals("p2", first.last.id)
        assertEquals("Title from node", first.last.caption)
        assertEquals(1, first.unseen)
        // Both versions unseen still count once: the older hidden row adds nothing.
        assertEquals(1, store.summaries().getValue(key).unseen)
        // A page passed on by another person is its own row and stays counted.
        store.record(key, PhotoArrivalStore.Stored("p3", "page", "bob", false, 300, "New", pk, ""))
        val second = store.summaries().getValue(key)
        assertEquals("p3", second.last.id)
        assertEquals(2, second.unseen)
        // Deleted locally: no preview and no unread count from the page.
        assertNull(store.summaries { _, _ -> PhotoArrivalStore.PageFacts(false) }[key])
        assertTrue(store.summaries { _, _ -> PhotoArrivalStore.PageFacts(false) }.isEmpty())
        // Delete all pages clears page arrivals only; photos stay.
        store.record(key, PhotoArrivalStore.Stored("ph", "photo", "ali", false, 400))
        store.clearPages()
        val after = store.summaries().getValue(key)
        assertEquals("ph", after.last.id)
        assertEquals(1, after.unseen)
        assertEquals(listOf("ph"), store.unseen(key, store.seenIds(key)).map { it.id })
        // Removing one page by key and label leaves the same author's other label.
        store.record(key, PhotoArrivalStore.Stored("pa", "page", "ali", false, 500, "A", pk, "a"))
        store.record(key, PhotoArrivalStore.Stored("pb", "page", "ali", false, 510, "B", pk, "b"))
        store.removePage(pk, "a")
        val left = store.summaries().getValue(key).last
        assertEquals("pb", left.id)
        store.removePage(pk)
        assertEquals("ph", store.summaries().getValue(key).last.id)
    }

    @Test fun settingsShowsOnePagesRowWithItsSpace() {
        val withPages = SettingsModel.build(SettingsInput(running = true, version = "0.3.35", pagesSpaceBytes = 2048), SettingsXmlTexts)
        val row = withPages.items.filterIsInstance<SettingsItem.Link>().single { it.target == SettingsTarget.PAGES_DELETE }
        assertEquals("Pages", row.title)
        assertEquals("Pages use 2 KB on this phone.", row.text)
        val without = SettingsModel.build(SettingsInput(running = true, version = "0.3.35", pagesSpaceBytes = null), SettingsXmlTexts)
        assertTrue(without.items.filterIsInstance<SettingsItem.Link>().none { it.target == SettingsTarget.PAGES_DELETE })
    }

    @Test fun browserChoicePrefersTheDefaultNeverPathweftAndSaysWhenThereIsNone() {
        assertEquals("com.browser.default",
            PageModel.browserPackage("com.pathweft.app", "com.browser.default",
                listOf("com.browser.other", "com.browser.default")))
        assertEquals("com.browser.other",
            PageModel.browserPackage("com.pathweft.app", "android", listOf("com.pathweft.app", "com.browser.other")))
        assertEquals("com.browser.other",
            PageModel.browserPackage("com.pathweft.app", "com.not.shown", listOf("com.browser.other")))
        assertNull(PageModel.browserPackage("com.pathweft.app", "com.pathweft.app", listOf("com.pathweft.app")))
        assertNull(PageModel.browserPackage("com.pathweft.app", "com.pathweft.app",
            listOf("com.pathweft.app", "android")))
        assertNull(PageModel.browserPackage("com.pathweft.app", null, emptyList()))
        assertEquals("No browser found on this phone.", PageXmlTexts.raw("pages_no_browser"))
        val viewer = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        assertTrue(viewer.contains("PageModel.browserPackage(packageName, defaultPackage, matches)"))
        assertTrue(viewer.contains("R.string.pages_no_browser"))
        val manifest = File("src/main/AndroidManifest.xml").readText()
        assertTrue(manifest.contains("<data android:scheme=\"https\" />"))
        assertTrue(manifest.contains("<data android:scheme=\"http\" />"))
    }

    @Test fun browserAddressPartsMarkTheHostForBoldText() {
        val idn = PageModel.browserAddressParts("https://bücher.example:8443/books?x=1#top")!!
        assertEquals("https://xn--bcher-kva.example:8443/books?x=1#top", idn.text)
        assertEquals("xn--bcher-kva.example", idn.text.substring(idn.hostStart, idn.hostEnd))
        val v6 = PageModel.browserAddressParts("https://[2001:DB8::1]:8443/x")!!
        assertEquals("[2001:db8::1]", v6.text.substring(v6.hostStart, v6.hostEnd))
        assertNull(PageModel.browserAddressParts("http://user@EXAMPLE.com/a"))
        assertNull(PageModel.browserAddressParts("ftp://example.com/"))
    }

    @Test fun viewerMenuHasReportFirstAndOwnGoneOffersNewVersionAndDelete() {
        assertEquals(
            listOf(R.id.pages_report, R.id.pages_block, R.id.pages_pass_on, R.id.pages_delete),
            PageModel.pageMenu(own = false, gone = false, updates = true).map { it.id },
        )
        assertEquals(
            listOf(R.id.pages_report, R.id.pages_block, R.id.pages_delete),
            PageModel.pageMenu(own = false, gone = true, updates = true).map { it.id },
        )
        assertEquals(
            listOf(R.id.pages_pass_on, R.id.pages_new_version, R.id.pages_take_down),
            PageModel.pageMenu(own = true, gone = false, updates = true).map { it.id },
        )
        assertEquals(
            listOf(R.id.pages_new_version, R.id.pages_delete),
            PageModel.pageMenu(own = true, gone = true, updates = true).map { it.id },
        )
        assertEquals(
            listOf(R.id.pages_delete),
            PageModel.pageMenu(own = true, gone = true, updates = false).map { it.id },
        )
    }

    @Test fun pageLinksParseStrictlyAndBrowserAddressesUseAsciiHosts() {
        val key = "a".repeat(64)
        assertEquals(PageModel.PageLink(key, ""), PageModel.parsePageLink("pathweft:page/1/$key/"))
        assertEquals(PageModel.PageLink(key, "home"), PageModel.parsePageLink("pathweft:page/1/$key/home"))
        assertEquals(PageModel.PageLink(key, "a-b-1"), PageModel.parsePageLink("pathweft:page/1/$key/a-b-1"))
        for (bad in listOf(
            "pathweft:page/1/${key}A/", "pathweft:page/1/${key.dropLast(1)}/", "pathweft:page/1/$key",
            "pathweft:page/1/$key/Home", "pathweft:page/1/$key/-x", "pathweft:page/1/$key/x?y=1",
            "pathweft:page/1/$key/x#y", "pathweft:page/2/$key/", "https://example.com/",
            "pathweft:page/1/$key/" + "a".repeat(33),
        )) assertNull(bad, PageModel.parsePageLink(bad))

        assertEquals("https://xn--bcher-kva.example/books?x=1#top",
            PageModel.browserAddress("https://bücher.example/books?x=1#top"))
        assertEquals("http://example.com:8080/a/long/path?q=1",
            PageModel.browserAddress("http://EXAMPLE.com:8080/a/long/path?q=1"))
        val long = "https://example.com/" + "a".repeat(400) + "?x=" + "b".repeat(200)
        assertEquals(long, PageModel.browserAddress(long))
        assertEquals("https://[2001:db8::1]:8443/x", PageModel.browserAddress("https://[2001:DB8::1]:8443/x"))
        for (bad in listOf("ftp://example.com/", "javascript:alert(1)", "data:text/html,x", "file:///tmp/x",
            "content://x/y", "intent://x#Intent;end", "tel:123", "sms:123", "market://details?id=x",
            "mailto:a@b.c", "example.com", "https://", "https://exa mple.com/", "https://example.com:abc/",
            "http://user@example.com/", "https://user:pass@example.com/x",
            "https://example.com/\u202Eevil", "https://example.com/a\u0000b",
            "https://exa\u200Bmple.com/", "https://example.com/\u061C")) {
            assertNull(bad, PageModel.browserAddress(bad))
        }
    }

    @Test fun linkAddressesRefuseUserPartControlAndDirectionMarks() {
        assertNull(PageModel.browserAddressParts("http://user@example.com/a"))
        assertNull(PageModel.browserAddressParts("https://user:pass@example.com/a"))
        assertNull(PageModel.browserAddressParts("https://example.com/a\u0000b"))
        assertNull(PageModel.browserAddressParts("https://example.com/a\u202Eb"))
        assertNull(PageModel.browserAddressParts("https://example.com/a\u2066b"))
        assertEquals("https://example.com/a", PageModel.browserAddress("https://example.com/a"))
    }

    @Test fun openGuardIgnoresTheFirstFiveHundredMilliseconds() {
        assertEquals(500L, PageModel.OPEN_GUARD_MS)
        assertFalse(PageModel.openTapAllowed(1000L, 1000L))
        assertFalse(PageModel.openTapAllowed(1000L, 1499L))
        assertTrue(PageModel.openTapAllowed(1000L, 1500L))
        assertTrue(PageModel.openTapAllowed(1000L, 1600L))
    }

    @Test fun conflictWarningAndBlockedAuthorLabels() {
        assertEquals("There are two different versions of this page. Be careful.",
            PageXmlTexts.raw("pages_conflict_warning"))
        assertEquals("There are two different versions of this page. Be careful.",
            PageModel.conflictWarning(true, texts))
        assertNull(PageModel.conflictWarning(false, texts))
        assertEquals("Not sent to: Ali, Walk group",
            PageModel.failedLine(listOf(PageFailed("ali", false, "x"), PageFailed("g1", true, "y")),
                mapOf("ali" to "Ali", "g1" to "Walk group"), texts))
        val key = "abcdef0123456789"
        assertEquals("Shop", PageBlockedAuthors.labelFor(key, "Shop", "Mira"))
        assertEquals("Mira", PageBlockedAuthors.labelFor(key, "", "Mira"))
        assertEquals("abcdef01", PageBlockedAuthors.labelFor(key, "", ""))
        assertEquals("abcdef01", PageBlockedAuthors.labelFrom(key, emptyMap()))
        assertEquals("Saved", PageBlockedAuthors.labelFrom(key, mapOf(key to "Saved")))
        assertEquals("Unblock", PageXmlTexts.raw("pages_unblock"))
        assertEquals("Blocked page authors", PageXmlTexts.raw("pages_blocked_authors"))
    }

    @Test fun bubbleMenuHasNoBlockOnOwnPage() {
        assertEquals(listOf(R.id.pages_report, R.id.pages_delete),
            PageModel.pageBubbleMenu(own = true).map { it.id })
        assertEquals(listOf(R.id.pages_report, R.id.pages_bubble_block, R.id.pages_delete),
            PageModel.pageBubbleMenu(own = false).map { it.id })
    }

    @Test fun takeDownAndNewerVersionInTheFake() {
        val fake = FakePageNode()
        val first = fake.publish("", "Shop", "Mira", 0, "<p>old</p>".toByteArray(), "ali", false)!!
        val second = fake.publish("", "Shop", "Mira", 0, "<p>new</p>".toByteArray(), null, false)!!
        assertTrue(second.version > first.version)
        val items = fake.listChatPages("ali", false)!!
        assertTrue(items.any { it.replaced && it.version == first.version })
        assertTrue(items.any { !it.replaced && it.version == second.version })
        val gone = fake.takeDown("")!!
        assertTrue(gone.version > second.version)
        val read = fake.read(first.pageKey, "")!!
        assertTrue(read.gone)
        assertNull(read.html)
        assertEquals(0, fake.space()!!.used)
        val goneItems = fake.listChatPages("ali", false)!!
        assertTrue(goneItems.all { it.gone })
    }

    @Test fun openPageUpdateDecisionHandlesNewerAndTakenDown() {
        fun read(version: Long, gone: Boolean, present: Boolean = true) = PageRead(
            pageKey = "a".repeat(64), label = "", present = present, gone = gone, version = version,
            html = if (gone) null else "<p>x</p>".toByteArray(),
        )
        assertEquals(PageModel.PageOpenUpdate.NONE, PageModel.openUpdate(2, false, read(2, false)))
        assertEquals(PageModel.PageOpenUpdate.NEW_VERSION, PageModel.openUpdate(2, false, read(3, false)))
        assertEquals(PageModel.PageOpenUpdate.GONE, PageModel.openUpdate(2, false, read(3, true)))
        assertEquals(PageModel.PageOpenUpdate.NONE, PageModel.openUpdate(3, true, read(3, true)))
        assertEquals(PageModel.PageOpenUpdate.NEW_VERSION, PageModel.openUpdate(3, true, read(4, false)))
        assertEquals(PageModel.PageOpenUpdate.NONE, PageModel.openUpdate(2, false, read(1, false, present = false)))
    }

    @Test fun refusedGoneForAGoneOwnPageCountsAsDelivered() {
        assertEquals("sent" to null, PageModel.pageRowState(own = true, gone = true, state = "failed", reason = "refused"))
        assertEquals("sent" to null, PageModel.pageRowState(own = true, gone = true, state = "failed", reason = "gone"))
        assertEquals("failed" to "refused", PageModel.pageRowState(own = true, gone = false, state = "failed", reason = "refused"))
        assertEquals("failed" to "refused", PageModel.pageRowState(own = false, gone = true, state = "failed", reason = "refused"))
        assertEquals("sent" to null, PageModel.pageRowState(own = true, gone = true, state = "sent", reason = null))
    }

    @Test fun publishAndTakeDownReportFailedChatsWithTryAgainAndRepeatTakeDown() {
        val fake = FakePageNode()
        fake.failChats += "ali"
        val published = fake.publish("", "Shop", "Mira", 0, "<p>x</p>".toByteArray(), "ali", false)!!
        assertEquals(1, published.failed.size)
        assertEquals("ali", published.failed.single().key)
        assertTrue(published.sent.isEmpty())
        assertEquals("Not sent to: Ali", PageModel.failedLine(published.failed, mapOf("ali" to "Ali"), texts))
        // Try again sends the stored page to the failed chat.
        fake.failChats.clear()
        assertTrue(fake.send(published.pageKey, published.label, "ali", false))
        assertEquals(1, fake.listChatPages("ali", false)!!.size)
        // A take-down with a failed chat names it; repeating keeps the same version and can deliver it.
        fake.failChats += "ali"
        val first = fake.takeDown("")!!
        assertEquals(1, first.failed.size)
        assertEquals("ali", first.failed.single().key)
        val second = fake.takeDown("")!!
        assertEquals(first.version, second.version)
        assertEquals(1, second.failed.size)
        fake.failChats.clear()
        val third = fake.takeDown("")!!
        assertEquals(first.version, third.version)
        assertTrue(third.failed.isEmpty())
        assertTrue(fake.listChatPages("ali", false)!!.all { it.gone })
    }

    @Test fun parseReadAbsentAndPublishSentRows() {
        val absent = PageModel.parseRead(JSONObject().put("page_key", "a".repeat(64)).put("label", "")
            .put("present", false).put("blocked", false).put("page_revision", 42))
        assertFalse(absent.present)
        assertEquals(42, absent.pageRevision)
        val pub = PageModel.parsePublish(JSONObject().put("page_key", "a".repeat(64)).put("label", "home")
            .put("version", 5).put("publish_ms", 1000).put("size", 10).put("html_sha256", "0".repeat(64))
            .put("sent", org.json.JSONArray().put(JSONObject().put("contact", "ali").put("id", "i1").put("revision", 7)))
            .put("failed", org.json.JSONArray().put(JSONObject().put("group", "g1").put("error", "item_queue_full")))
            .put("page_revision", 7))
        assertEquals(1, pub.sent.size)
        assertEquals("ali", pub.sent.single().key)
        assertFalse(pub.sent.single().group)
        assertEquals(1, pub.failed.size)
        assertEquals("g1", pub.failed.single().key)
        assertTrue(pub.failed.single().group)
        assertEquals("item_queue_full", pub.failed.single().error)
        assertEquals(7, pub.pageRevision)
    }
}
