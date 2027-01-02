package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import javax.xml.parsers.DocumentBuilderFactory

/** Static checks for the locked page viewer and its process isolation. */
class PageSecurityTest {
    private val banned = "addJavascript" + "Interface"

    private fun sources(folder: File): List<File> = folder.walkTopDown()
        .filter { it.isFile && (it.extension == "kt" || it.extension == "java") }
        .toList()

    @Test fun noSourceFileContainsAJavaScriptInterface() {
        val roots = listOf("src/main", "src/debug", "src/linktest").map(::File).filter { it.exists() }
        assertTrue(roots.isNotEmpty())
        val files = roots.flatMap { sources(it) }
        assertTrue(files.size > 50)
        val offenders = files.filter { banned in it.readText() }.map { it.path }
        assertEquals(emptyList<String>(), offenders)
    }

    @Test fun viewerRunsInItsOwnProcessAndIsNotExported() {
        val android = "http://schemas.android.com/apk/res/android"
        val doc = DocumentBuilderFactory.newInstance().apply { isNamespaceAware = true }
            .newDocumentBuilder().parse(File("src/main/AndroidManifest.xml"))
        val activities = doc.getElementsByTagName("activity")
        var found: Element? = null
        for (i in 0 until activities.length) {
            val e = activities.item(i) as Element
            if (e.getAttributeNS(android, "name") == ".PageViewerActivity") found = e
        }
        assertTrue(found != null)
        assertEquals(":viewer", found!!.getAttributeNS(android, "process"))
        assertEquals("false", found.getAttributeNS(android, "exported"))
    }

    @Test fun viewerKeepsEveryWallOn() {
        val source = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        assertTrue(source.contains("javaScriptEnabled = false"))
        assertTrue(source.contains("domStorageEnabled = false"))
        assertTrue(source.contains("databaseEnabled = false"))
        assertTrue(source.contains("allowFileAccess = false"))
        assertTrue(source.contains("allowContentAccess = false"))
        assertTrue(source.contains("blockNetworkLoads = true"))
        assertTrue(source.contains("blockNetworkImage = true"))
        assertTrue(source.contains("setSupportMultipleWindows(false)"))
        assertTrue(source.contains("setGeolocationEnabled(false)"))
        assertTrue(source.contains("shouldOverrideUrlLoading"))
        assertTrue(source.contains("onRenderProcessGone"))
        assertTrue(source.contains("handler?.cancel()"))
        assertTrue(source.contains("request?.deny()"))
        assertTrue(source.contains("loadUrl(\"about:blank\")"))
        assertFalse(source.contains("evaluateJavascript"))
        assertFalse(source.contains("window.pathweft"))
        assertFalse(source.contains("NodeController"))
    }

    @Test fun reportBlockAndDeleteAreSeparateOnTheBubbleMenuAndViewerBar() {
        val bubble = File("src/main/java/org/estudely/pathweft/PageViews.kt").readText()
        assertTrue(bubble.contains("PageModel.pageBubbleMenu(item.mine || item.own)"))
        assertTrue(bubble.contains("R.id.pages_report ->"))
        assertTrue(bubble.contains("R.id.pages_bubble_block ->"))
        assertTrue(bubble.contains("R.id.pages_delete, R.string.pages_delete") || bubble.contains("else ->"))
        val viewer = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        assertTrue(viewer.contains("PageModel.pageMenu(own, gone, updates, shared)"))
        assertTrue(viewer.contains("R.id.pages_report -> ACTION_REPORT"))
        assertTrue(viewer.contains("R.id.pages_block -> ACTION_BLOCK"))
        assertTrue(viewer.contains("R.id.pages_delete -> ACTION_DELETE"))
        assertTrue(viewer.contains("R.id.pages_pass_on -> ACTION_PASS_ON"))
        val model = File("src/main/java/org/estudely/pathweft/PageModel.kt").readText()
        assertTrue(model.contains("R.id.pages_report, R.string.pages_report"))
        assertTrue(model.contains("R.id.pages_block, R.string.pages_block"))
        assertTrue(model.contains("R.id.pages_delete, R.string.pages_delete"))
        assertTrue(model.contains("R.id.pages_new_version, R.string.pages_new_version"))
        // Decision 2: block and unblock send only the page key, never a label.
        val bridge = File("src/main/java/org/estudely/pathweft/PageNodeBridge.kt").readText()
        assertTrue(bridge.contains("resultOf(\"page_block\", JSONObject().put(\"page_key\", pageKey))"))
        assertTrue(bridge.contains("resultOf(\"page_unblock\", JSONObject().put(\"page_key\", pageKey))"))
        assertTrue(bridge.contains("resultOf(\"page_delete\", JSONObject().put(\"page_key\", pageKey).put(\"label\", label))"))
    }

    @Test fun viewerLinksNeedATapAndOnlyBrowserOrPageLinksAct() {
        val viewer = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        assertTrue(viewer.contains("!request.isForMainFrame || request.isRedirect || !request.hasGesture()"))
        assertTrue(viewer.contains("PageModel.parsePageLink(raw)"))
        assertTrue(viewer.contains("ACTION_VIEW"))
        assertTrue(viewer.contains("R.string.pages_open_title"))
        assertTrue(viewer.contains("R.id.pages_open_address"))
        assertTrue(viewer.contains("setHorizontallyScrolling(false)"))
        assertFalse(viewer.contains("setHorizontallyScrolling(true)"))
        assertTrue(viewer.contains("StyleSpan"))
        assertTrue(viewer.contains("MaxHeightScrollView"))
        assertTrue(viewer.contains("PageModel.browserAddressParts(raw)"))
        assertTrue(viewer.contains("PageHtml.ORIGIN + \"#\""))
        assertFalse(viewer.contains("addJavascriptInterface"))
        // The list of refused schemes is never opened; only the http/https dialog starts ACTION_VIEW.
        assertEquals(1, Regex("Intent\\(Intent\\.ACTION_VIEW").findAll(viewer).count())
    }

    @Test fun composerHasOnePlusButtonWithPhotoAndPage() {
        val source = File("src/main/java/org/estudely/pathweft/ChatViews.kt").readText()
        assertFalse(source.contains("val page: TextView"))
        assertFalse(source.contains("row.addView(page"))
        val photo = File("src/main/java/org/estudely/pathweft/PhotoView.kt").readText()
        assertTrue(photo.contains("R.drawable.ic_plus"))
        val chat = File("src/main/java/org/estudely/pathweft/GroupChatActivity.kt").readText()
        assertTrue(chat.contains("R.id.pages_menu_photo, R.string.pages_option_photo"))
        assertTrue(chat.contains("R.id.pages_menu_page, R.string.pages_option_page"))
        val viewer = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        assertTrue(viewer.contains("R.drawable.ic_chat_back"))
        assertTrue(viewer.contains("R.id.pages_menu"))
        assertTrue(viewer.contains("R.id.pages_report -> ACTION_REPORT"))
        assertTrue(viewer.contains("R.id.pages_pass_on -> ACTION_PASS_ON"))
        val bubble = File("src/main/java/org/estudely/pathweft/PageViews.kt").readText()
        assertTrue(bubble.contains("page.replaced -> texts.text(PageMsg.REPLACED_BY_NEWER)"))
        assertTrue(bubble.contains("if (line.isEmpty()) View.GONE"))
    }

    @Test fun reportShowsPageAndFromWithTheRestBehindWhatIsSent() {
        val source = File("src/main/java/org/estudely/pathweft/PageViews.kt").readText()
        assertTrue(source.contains("R.id.pages_report_page"))
        assertTrue(source.contains("R.id.pages_report_from"))
        assertTrue(source.contains("R.id.pages_report_what_sent"))
        assertTrue(source.contains("R.id.pages_report_details"))
        assertTrue(source.contains("PageMsg.REPORT_WHAT_SENT"))
        assertTrue(source.contains("detailsScroll.visibility != View.VISIBLE"))
        assertTrue(source.contains("PageMsg.REPORT_NO_FACTS"))
        // The facts child stays visible inside the scroll view that "What is sent" opens.
        assertTrue(source.contains("id = R.id.pages_report_details\n            text = shownFacts"))
        // What is sent stays the same facts plus From.
        assertTrue(source.contains("val safeFacts = facts.trim().ifEmpty { texts.text(PageMsg.REPORT_NO_FACTS) }"))
        assertTrue(source.contains("val shownFacts = if (senderName.isNullOrBlank()) safeFacts else safeFacts + \"\\nFrom: \$senderName\""))
        assertTrue(source.contains("append(shownFacts)"))
    }

    @Test fun openViewerReloadsNewerVersionByTapAndReplacesOnTakeDown() {
        val viewer = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        assertTrue(viewer.contains("override fun onNewIntent(newIntent: Intent)"))
        assertTrue(viewer.contains("R.id.pages_newer"))
        assertTrue(viewer.contains("R.string.pages_new_version"))
        assertTrue(viewer.contains("setOnClickListener { applyPendingUpdate() }"))
        assertTrue(viewer.contains("pendingUpdate = newIntent"))
        assertTrue(viewer.contains("setIntent(newIntent)"))
        assertTrue(viewer.contains("showIntent()"))
        // A gone update replaces the page immediately; a live update waits for the bar tap.
        val goneBranch = viewer.indexOf("if (gone) {")
        val goneImmediate = viewer.indexOf("pendingUpdate = null", goneBranch)
        assertTrue(goneImmediate > goneBranch)
        val chat = File("src/main/java/org/estudely/pathweft/GroupChatActivity.kt").readText()
        assertTrue(chat.contains("startWatchingViewer("))
        assertTrue(chat.contains("PageModel.openUpdate("))
        assertTrue(chat.contains("FLAG_ACTIVITY_SINGLE_TOP"))
        val controller = File("src/main/java/org/estudely/pathweft/NodeController.kt").readText()
        assertTrue(controller.contains("pagesChangedListener"))
        assertTrue(controller.contains("pages_changed"))
    }

    @Test fun editorPictureUsesTheSystemPickerAndSharedPhotoPrepWithoutPermissions() {
        val editor = File("src/main/java/org/estudely/pathweft/PageEditorActivity.kt").readText()
        assertTrue(editor.contains("PhotoFlow.pickIntent()"))
        assertTrue(editor.contains("PhotoFlow.readPicked("))
        assertTrue(editor.contains("PhotoPrep.prepareForPage("))
        assertTrue(editor.contains("R.id.pages_editor_add_picture"))
        assertTrue(editor.contains("R.id.pages_editor_picture"))
        assertTrue(editor.contains("R.id.pages_editor_remove_picture"))
        assertTrue(editor.contains("PageMsg.TEXT_TOO_LONG_PICTURE"))
        assertTrue(editor.contains("PageModel.PICTURE_AIM_BYTES"))
        assertTrue(editor.contains("pictureDataUrl = PageModel.pictureDataUrl"))
        assertTrue(editor.indexOf("pages_editor_add_picture") < editor.indexOf("R.id.pages_editor_text"))
        val manifest = File("src/main/AndroidManifest.xml").readText()
        assertFalse(manifest.contains("READ_MEDIA_IMAGES"))
        assertFalse(manifest.contains("READ_EXTERNAL_STORAGE"))
        val flow = File("src/main/java/org/estudely/pathweft/PhotoFlow.kt").readText()
        assertTrue(flow.contains("MediaStore.ACTION_PICK_IMAGES"))
        assertTrue(flow.contains("fun readPicked("))
    }


    @Test fun viewerSetsADeadProcessWideProxyBeforeTheFirstWebView() {
        val source = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        assertTrue(source.contains("ProxyConfig.Builder()"))
        assertTrue(source.contains("addProxyRule(DEAD_PROXY)"))
        assertTrue(source.contains("private const val DEAD_PROXY = \"127.0.0.1:9\""))
        assertTrue(source.contains("removeImplicitRules()"))
        assertTrue(source.contains("ProxyController.getInstance().setProxyOverride"))
        assertTrue(source.contains("WebViewFeature.PROXY_OVERRIDE"))
        assertTrue(source.contains("setNetworkAvailable(false)"))
        assertFalse(source.contains("addDirect("))
        val onCreate = source.substringAfter("override fun onCreate").substringBefore("private fun setupDeadProxy")
        assertTrue(onCreate.contains("setupDeadProxy()"))
        assertFalse(onCreate.contains("showIntent()"))
        // The page is loaded only after the proxy listener fired, never before creating a WebView.
        val show = source.substringAfter("private fun showIntent").substringBefore("private fun finishWith")
        assertTrue(show.indexOf("refusal") < show.indexOf("createLockedWebView()"))
        assertTrue(source.contains("if (proxyState == PROXY_STARTING) return"))
    }

    @Test fun viewerWithoutProxyOverrideRefusesPagesWithForbiddenMarkup() {
        val source = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        assertTrue(source.contains("PageHtml.containsForbiddenTag(text)"))
        assertTrue(source.contains("R.string.pages_webview_update"))
        val strings = File("src/main/res/values/pages.xml").readText()
        assertTrue(strings.contains("This page cannot be shown safely on this phone. Update Android System WebView."))
        // No other component runs in the viewer process where the process-wide proxy override applies.
        val manifest = File("src/main/AndroidManifest.xml").readText()
        assertEquals(1, Regex("android:process=\":viewer\"").findAll(manifest).count())
    }

    @Test fun viewerLoadsOnlyDataUrlsAndBlocksTheRest() {
        val source = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        assertTrue(source.contains("request?.url?.scheme?.lowercase() == \"data\""))
        assertTrue(source.contains("WebResourceResponse(\"text/plain\", \"utf-8\", 403"))
        assertTrue(source.contains("loadDataWithBaseURL("))
    }

    @Test fun pageLinkViewerActionsUseTheItemItself() {
        val chat = File("src/main/java/org/estudely/pathweft/GroupChatActivity.kt").readText()
        val result = chat.substringAfter("override fun onActivityResult").substringBefore("val node = PhotoNodeHolder")
        // Opened through a page link the item id is not in the bubble list, so every action gets the stored item.
        assertTrue(result.contains("val item = stored ?: id?.let { pageById(it) }"))
        assertTrue(result.contains("ACTION_REPORT -> reportPageItem(item)"))
        assertTrue(result.contains("ACTION_BLOCK -> blockPageItem(item)"))
        assertTrue(result.contains("ACTION_DELETE -> deletePageItem(item)"))
        assertTrue(result.contains("ACTION_PASS_ON -> passOnPage(item)"))
        assertFalse(result.contains("actions.reportPage(item.id)"))
        assertFalse(result.contains("actions.blockPage(item.id)"))
        assertFalse(result.contains("actions.deletePage(item.id)"))
        assertTrue(chat.contains("private fun reportPageItem(item: PageItem)"))
        assertTrue(chat.contains("private fun blockPageItem(item: PageItem)"))
        assertTrue(chat.contains("private fun deletePageItem(item: PageItem)"))
    }

    @Test fun viewerRefusesWrongAddressesAndNeverOpensPathweftItself() {
        val viewer = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        val model = File("src/main/java/org/estudely/pathweft/PageModel.kt").readText()
        val strings = File("src/main/res/values/pages.xml").readText()
        assertTrue(strings.contains("This address looks wrong."))
        assertTrue(viewer.contains("if (address == null)"))
        assertTrue(viewer.contains("R.string.pages_address_wrong"))
        assertTrue(viewer.contains("CATEGORY_BROWSABLE"))
        assertTrue(viewer.contains("packageManager.queryIntentActivities(intent, PackageManager.MATCH_DEFAULT_ONLY)"))
        assertTrue(viewer.contains("packageManager.resolveActivity(intent, PackageManager.MATCH_DEFAULT_ONLY)"))
        assertTrue(viewer.contains("PageModel.browserPackage(packageName, defaultPackage, matches)"))
        assertTrue(viewer.contains("R.string.pages_no_browser"))
        assertTrue(viewer.contains("PageModel.openTapAllowed(shownAt, android.os.SystemClock.uptimeMillis())"))
        assertTrue(viewer.contains("open.isEnabled = false"))
        assertTrue(viewer.contains("postDelayed({ if (dialog.isShowing) open.isEnabled = true }, PageModel.OPEN_GUARD_MS)"))
        assertTrue(model.contains("authority.contains('@')"))
        assertTrue(model.contains("Character.isISOControl(cp) || refusedInName(cp)"))
    }

    @Test fun settingsShowsBlockedPageAuthorsWithUnblockAndNoBlockOnOwnPage() {
        val settings = File("src/main/java/org/estudely/pathweft/PageSettingsActivity.kt").readText()
        val dialogs = File("src/main/java/org/estudely/pathweft/PageViews.kt").readText()
        val model = File("src/main/java/org/estudely/pathweft/PageModel.kt").readText()
        val place = File("src/main/java/org/estudely/pathweft/SettingsPlaceActivity.kt").readText()
        val manifest = File("src/main/AndroidManifest.xml").readText()
        assertTrue(settings.contains("R.string.pages_blocked_authors"))
        assertTrue(settings.contains("R.string.pages_unblock"))
        assertTrue(settings.contains("node.blocks()"))
        assertTrue(settings.contains("PageNodeHolder.node().unblock(pageKey)"))
        assertTrue(settings.contains("PageBlockedAuthors.labelFrom(key, stored)"))
        assertTrue(dialogs.contains("PageBlockedAuthors.save(activity, item.pageKey, item.title, item.name)"))
        assertTrue(place.contains("PageSettingsActivity::class.java"))
        assertTrue(manifest.contains(".PageSettingsActivity"))
        // No Block entry on one's own bubble; the viewer menu already leaves it out for own pages.
        assertTrue(model.contains("if (!own) out += PageMenuEntry(R.id.pages_bubble_block, R.string.pages_block)"))
        assertTrue(model.contains("PageMenuEntry(R.id.pages_block, R.string.pages_block)"))
    }

    @Test fun conflictWarningAppearsInViewerAndBubble() {
        val bubble = File("src/main/java/org/estudely/pathweft/PageViews.kt").readText()
        val viewer = File("src/main/java/org/estudely/pathweft/PageViewerActivity.kt").readText()
        val model = File("src/main/java/org/estudely/pathweft/PageModel.kt").readText()
        val strings = File("src/main/res/values/pages.xml").readText()
        assertTrue(strings.contains("There are two different versions of this page. Be careful."))
        assertTrue(bubble.contains("PageModel.conflictWarning(page.conflict, texts)"))
        assertTrue(bubble.contains("R.id.pages_bubble_warning"))
        assertTrue(viewer.contains("EXTRA_CONFLICT"))
        assertTrue(viewer.contains("R.id.pages_conflict"))
        assertTrue(viewer.contains("R.string.pages_conflict_warning"))
        assertTrue(model.contains("fun conflictWarning(conflict: Boolean, texts: PageTexts)"))
        assertTrue(model.contains("PageMsg.CONFLICT_WARNING"))
    }

    @Test fun publishAndTakeDownFailedChatsOfferTryAgain() {
        val editor = File("src/main/java/org/estudely/pathweft/PageEditorActivity.kt").readText()
        val chat = File("src/main/java/org/estudely/pathweft/GroupChatActivity.kt").readText()
        val views = File("src/main/java/org/estudely/pathweft/PageViews.kt").readText()
        val model = File("src/main/java/org/estudely/pathweft/PageModel.kt").readText()
        val strings = File("src/main/res/values/pages.xml").readText()
        assertTrue(strings.contains("Not sent to: %1\u0024s") || strings.contains("Not sent to: %1\$s"))
        assertTrue(strings.contains("Try again"))
        assertTrue(model.contains("val failedRows = result.optJSONArray(\"failed\")"))
        assertTrue(model.contains("fun failedLine("))
        assertTrue(views.contains("fun notSentDialog("))
        assertTrue(views.contains("R.string.pages_try_again"))
        assertTrue(editor.contains("if (result.failed.isEmpty())"))
        assertTrue(editor.contains("retryPublish("))
        assertTrue(editor.contains("onTryAgain = { retryPublish("))
        assertTrue(chat.contains("private fun takeDownNow(item: PageItem)"))
        assertTrue(chat.contains("onTryAgain = { takeDownNow(item) }"))
    }
}
