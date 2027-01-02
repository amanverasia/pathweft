package org.estudely.pathweft

import android.content.res.Resources
import org.json.JSONArray
import org.json.JSONObject
import java.security.SecureRandom
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Base64
import java.util.Locale

/** What one page looks like in a chat, before the viewer asks for its facts. Pure, so JVM tests cover it. */
internal data class PageItem(
    val id: String,
    val pageKey: String,
    val label: String,
    val version: Long,
    val gone: Boolean,
    val mine: Boolean,
    val authorId: String,
    val peerName: String = "",
    val title: String,
    val name: String,
    val publishMs: Long,
    val endMs: Long = 0,
    val size: Int = 0,
    val own: Boolean = false,
    val claim: String = "none",
    val claimContact: String? = null,
    /** Saved contact name resolved by the app from its own contact names; never a name from the engine. */
    val claimName: String? = null,
    val conflict: Boolean = false,
    val blocked: Boolean = false,
    val state: String = "received",
    val reason: String? = null,
    val progress: Int = 0,
    val retry: Boolean = false,
    val createdMs: Long = 0,
    val sentAtMs: Long = 0,
    val recipientsTotal: Int = 0,
    val sentCount: Int = 0,
    val replaced: Boolean = false,
    /** False when this phone has no stored page for (pageKey, label); row state still says if it is on its way. */
    val present: Boolean = true,
    /** Own rows: the stored copy's stage (`waiting`, `uploading`, `stored`), null when nearby only. */
    val store: String? = null,
    /** True when Internet is usable now; an own page then does not wait for the phones to meet. */
    val internetOn: Boolean = false,
    /** A page in a group chat: several phones get it, so no line names one phone. */
    val group: Boolean = false,
    /** Own pages: marked for all contacts (E-148 V). */
    val shared: Boolean = false,
) {
    val key: String get() = "page:" + (id.ifEmpty { "$pageKey/$label/v$version" })
}

internal data class PageListRow(
    val pageKey: String,
    val label: String,
    val title: String,
    val name: String,
    val version: Long,
    val publishMs: Long,
    val endMs: Long,
    val gone: Boolean,
    val own: Boolean,
    val size: Int,
    val claim: String,
    val claimContact: String?,
    val blocked: Boolean,
    val conflict: Boolean,
    val shared: Boolean = false,
)

internal data class PageRead(
    val pageKey: String,
    val label: String,
    val present: Boolean,
    val blocked: Boolean = false,
    val own: Boolean = false,
    val gone: Boolean = false,
    val version: Long = 0,
    val publishMs: Long = 0,
    val endMs: Long = 0,
    val title: String = "",
    val name: String = "",
    val size: Int = 0,
    val htmlSha256: String = "",
    val claim: String = "none",
    val claimContact: String? = null,
    val conflict: Boolean = false,
    val header: ByteArray? = null,
    val html: ByteArray? = null,
    val pageRevision: Long = 0,
)

internal data class PageSent(val key: String, val group: Boolean, val id: String, val revision: Long)

internal data class PageFailed(val key: String, val group: Boolean, val error: String)

internal data class PagePublish(
    val pageKey: String,
    val label: String,
    val version: Long,
    val publishMs: Long,
    val size: Int,
    val htmlSha256: String,
    val header: ByteArray?,
    val sent: List<PageSent>,
    val failed: List<PageFailed> = emptyList(),
    val pageRevision: Long,
    val shared: Boolean = false,
)

internal data class PageShare(val shared: Boolean, val pageRevision: Long)

internal data class PageVisit(val sent: String, val pageRevision: Long)

/** One page on a contact's published list (page_shelf). [have] is the version held here, 0 = none. */
internal data class PageShelfEntry(
    val label: String,
    val title: String,
    val version: Long,
    val publishMs: Long,
    val endMs: Long,
    val gone: Boolean,
    val have: Long,
)

/** The open ask of one contact (page_shelf.ask); absent when there is none. */
internal data class PageShelfAsk(
    val label: String?,
    val askedMs: Long,
    val sent: String,
    val percent: Int? = null,
    val problem: String? = null,
)

/** What this phone knows of one contact's published list (page_shelf). */
internal data class PageShelf(
    val contact: String,
    val pageKey: String? = null,
    val heardMs: Long? = null,
    val pages: List<PageShelfEntry> = emptyList(),
    val ask: PageShelfAsk? = null,
    val pageRevision: Long = 0,
)

internal data class PageShelfTop(val text: String, val askAgain: Boolean)

internal data class PageShelfRowView(
    val row: PageShelfEntry,
    val title: String,
    val dateLine: String,
    val statusLine: String?,
)

internal data class PageShelfOpen(
    /** Open the copy on this phone at once. */
    val open: Boolean,
    /** Ask the author's phone for the newest version. */
    val ask: Boolean,
    /** The viewer's date row when [open] is true. */
    val dateLine: String,
    /** The tapped label waits to open by itself when the page arrives while the screen is open. */
    val waitForArrival: Boolean = false,
)

internal enum class PageEditorKind { NEW_FROM_CHAT, NEW_WITHOUT_CHAT, NEW_VERSION }

/** What the editor says and does for the three ways it opens (E-148 V). */
internal data class PageEditorUi(
    val kind: PageEditorKind,
    val showShareSwitch: Boolean,
    val shareDefault: Boolean,
    val shareLabel: String?,
    val note: String,
    val extraNote: String?,
    val previewButton: String,
    val newVersionNote: String?,
)

internal data class PageDelete(val deleted: Int, val freed: Long, val pageRevision: Long)

internal data class PageSpace(
    val used: Long,
    val limit: Long = PageModel.SPACE_LIMIT,
    val count: Int = 0,
    val countLimit: Int = PageModel.COUNT_LIMIT,
    val htmlLimit: Int = PageModel.HTML_LIMIT,
    val blocks: Int = 0,
    val blocksLimit: Int = PageModel.BLOCK_LIMIT,
)

internal data class PageReport(val text: String, val pageKey: String, val label: String, val version: Long)

internal data class PageAuthorLines(val primary: String, val passed: String? = null)

internal enum class PageMsg {
    ADD_PAGE, ADD_MEDIA, OPTION_PHOTO, OPTION_PAGE, OPEN_TITLE, OPEN_BUTTON, DONT_HAVE, MAKE_TITLE, WRITE_TAB, HTML_TAB, TITLE_LABEL, NAME_LABEL, NAME_NOTE, COLOUR_LABEL, TEXT_LABEL,
    HTML_HINT, PICK_HTML, SIZE, TOO_LARGE, PREVIEW, CANCEL, SEND, SAVE_NEW_VERSION, NEW_VERSION_NOTE,
    ADD_PICTURE, REMOVE_PICTURE, PICTURE_WORD, PICTURE_NOT_PHOTO, PICTURE_TOO_LARGE, PICTURE_NO_ROOM, TEXT_TOO_LONG_PICTURE,
    TITLE_PROBLEM, NAME_PROBLEM, FILE_NOT_HTML, COULD_NOT_READ,
    REPORT, BLOCK, DELETE, PASS_ON, NEW_VERSION, TAKE_DOWN, TAKE_DOWN_TITLE, TAKE_DOWN_BODY, PAGE_WORD,
    DATE, PUBLISHED, ENDS, BY_YOU, BY_CONTACT, CALLS_ITSELF, CALLS_ITSELF_NOTHING, PASSED_ON_BY, YOU_WORD,
    STATUS_SENDING, STATUS_WAITING, STATUS_SENT, STATUS_SENT_N_OF_M, STATUS_NO_ROOM, STATUS_EXPIRED, STATUS_NOT_SENT,
    STATUS_RECEIVING, STATUS_PAUSED, STATUS_RECEIVED, STATUS_FAILED, STATUS_FAILED_ASK, STATUS_FUTURE,
    REPLACED_BY_NEWER, CHAT_PREVIEW, CHAT_PREVIEW_PLAIN, NOTICE_FROM, CONFLICT_WARNING, NOT_SENT_TO, NOT_SENT_TITLE, TRY_AGAIN,
    REPORT_TITLE, REPORT_PAGE, REPORT_FROM, REPORT_WHAT_SENT, REPORT_NO_FACTS, REPORT_PROMPT, SEND_REPORT, BLOCK_TITLE, BLOCK_THIS_AUTHOR, BLOCK_THIS_AUTHOR_NOTE,
    BLOCK_CONTACT, BLOCK_CONTACT_NOTE, BLOCK_DONE, DELETE_ASK_TITLE, DELETE_ASK_BODY, DELETE_DONE,
    PASS_ON_TITLE, PASS_ON_EMPTY, PASS_ON_DONE, SETTINGS_SPACE, DELETE_ALL, DELETE_ALL_ASK,
    DELETED_ALL, COULD_NOT_DELETE,
    ERROR_BAD_REQUEST, ERROR_BAD_LABEL, ERROR_BAD_HEADER, ERROR_BAD_SIGNATURE, ERROR_UNKNOWN_VERSION,
    ERROR_CONFLICT, ERROR_SPACE_FULL, ERROR_NOT_FOUND, ERROR_NOT_OWN, ERROR_GONE, ERROR_BLOCKED, ERROR_BAD_CHAT,
    ERROR_STORAGE, ERROR_KEY_DAMAGED, ERROR_QUEUE_FULL, ERROR_ITEM_SPACE_FULL, ERROR_TIMEOUT, ERROR_NOT_SENT, ERROR_NETWORK,
    ERROR_GENERIC, ERROR_UNKNOWN_COMMAND, TAKEN_DOWN, ERROR_SHELF_FULL,
    PERSON_PAGES, PERSON_PAGE_ONE, PERSON_PAGE_MANY, PERSON_NO_PAGES,
    BY_TITLE, ASKING, NEWEST_AS_OF, NO_ANSWER, NO_ANSWER_HEARD, ASK_AGAIN,
    PUBLISHED_DAY, NOT_HERE, ROW_NEW_VERSION, WAITING_PHONE, LOADING, EMPTY_SHELF, NO_LONGER_PUBLISHES,
    VIEWER_NEWEST_AS_OF, VIEWER_OLDER_NOT_HERE,
    ALSO_PUBLISH, SHARE_NOTE, NO_CHAT_NOTE, PUBLISH, SHARED_VERSION_NOTE,
    PUBLISH_CONTACTS, STOP_PUBLISHING, STOP_PUBLISHING_TITLE, STOP_PUBLISHING_BODY,
    YOUR_PAGES, FOR_ALL_CONTACTS, ONLY_IN_CHATS, STATUS_TAKEN_DOWN, NO_VISITS_NOTE, DELETE_ALL_ASK_SHARED,
}

internal val PAGE_STRINGS: Map<PageMsg, Int> = mapOf(
    PageMsg.ADD_PAGE to R.string.pages_add_page,
    PageMsg.ADD_MEDIA to R.string.pages_add_media,
    PageMsg.OPTION_PHOTO to R.string.pages_option_photo,
    PageMsg.OPTION_PAGE to R.string.pages_option_page,
    PageMsg.OPEN_TITLE to R.string.pages_open_title,
    PageMsg.OPEN_BUTTON to R.string.pages_open_button,
    PageMsg.DONT_HAVE to R.string.pages_dont_have,
    PageMsg.MAKE_TITLE to R.string.pages_make_title,
    PageMsg.WRITE_TAB to R.string.pages_write_tab,
    PageMsg.HTML_TAB to R.string.pages_html_tab,
    PageMsg.TITLE_LABEL to R.string.pages_title_label,
    PageMsg.NAME_LABEL to R.string.pages_name_label,
    PageMsg.NAME_NOTE to R.string.pages_name_note,
    PageMsg.COLOUR_LABEL to R.string.pages_colour_label,
    PageMsg.TEXT_LABEL to R.string.pages_text_label,
    PageMsg.HTML_HINT to R.string.pages_html_hint,
    PageMsg.PICK_HTML to R.string.pages_pick_html,
    PageMsg.SIZE to R.string.pages_size,
    PageMsg.TOO_LARGE to R.string.pages_too_large,
    PageMsg.PREVIEW to R.string.pages_preview,
    PageMsg.CANCEL to R.string.pages_cancel,
    PageMsg.SEND to R.string.pages_send,
    PageMsg.SAVE_NEW_VERSION to R.string.pages_save_new_version,
    PageMsg.NEW_VERSION_NOTE to R.string.pages_new_version_note,
    PageMsg.ADD_PICTURE to R.string.pages_add_picture,
    PageMsg.REMOVE_PICTURE to R.string.pages_remove_picture,
    PageMsg.PICTURE_WORD to R.string.pages_picture_word,
    PageMsg.PICTURE_NOT_PHOTO to R.string.pages_picture_not_photo,
    PageMsg.PICTURE_TOO_LARGE to R.string.pages_picture_too_large,
    PageMsg.PICTURE_NO_ROOM to R.string.pages_picture_no_room,
    PageMsg.TEXT_TOO_LONG_PICTURE to R.string.pages_text_too_long_picture,
    PageMsg.TITLE_PROBLEM to R.string.pages_title_problem,
    PageMsg.NAME_PROBLEM to R.string.pages_name_problem,
    PageMsg.FILE_NOT_HTML to R.string.pages_file_not_html,
    PageMsg.COULD_NOT_READ to R.string.pages_could_not_read,
    PageMsg.REPORT to R.string.pages_report,
    PageMsg.BLOCK to R.string.pages_block,
    PageMsg.DELETE to R.string.pages_delete,
    PageMsg.PASS_ON to R.string.pages_pass_on,
    PageMsg.NEW_VERSION to R.string.pages_new_version,
    PageMsg.TAKE_DOWN to R.string.pages_take_down,
    PageMsg.TAKE_DOWN_TITLE to R.string.pages_take_down_title,
    PageMsg.TAKE_DOWN_BODY to R.string.pages_take_down_body,
    PageMsg.PAGE_WORD to R.string.pages_page_word,
    PageMsg.DATE to R.string.pages_date,
    PageMsg.PUBLISHED to R.string.pages_published,
    PageMsg.ENDS to R.string.pages_ends,
    PageMsg.BY_YOU to R.string.pages_by_you,
    PageMsg.BY_CONTACT to R.string.pages_by_contact,
    PageMsg.CALLS_ITSELF to R.string.pages_calls_itself,
    PageMsg.CALLS_ITSELF_NOTHING to R.string.pages_calls_itself_nothing,
    PageMsg.PASSED_ON_BY to R.string.pages_passed_on_by,
    PageMsg.YOU_WORD to R.string.pages_you_word,
    PageMsg.STATUS_SENDING to R.string.pages_status_sending,
    PageMsg.STATUS_WAITING to R.string.pages_status_waiting,
    PageMsg.STATUS_SENT to R.string.pages_status_sent,
    PageMsg.STATUS_SENT_N_OF_M to R.string.pages_status_sent_n_of_m,
    PageMsg.STATUS_NO_ROOM to R.string.pages_status_no_room,
    PageMsg.STATUS_EXPIRED to R.string.pages_status_expired,
    PageMsg.STATUS_NOT_SENT to R.string.pages_status_not_sent,
    PageMsg.STATUS_RECEIVING to R.string.pages_status_receiving,
    PageMsg.STATUS_PAUSED to R.string.pages_status_paused,
    PageMsg.STATUS_RECEIVED to R.string.pages_status_received,
    PageMsg.STATUS_FAILED to R.string.pages_status_failed,
    PageMsg.STATUS_FAILED_ASK to R.string.pages_status_failed_ask,
    PageMsg.STATUS_FUTURE to R.string.pages_status_future,
    PageMsg.REPLACED_BY_NEWER to R.string.pages_replaced_by_newer,
    PageMsg.CHAT_PREVIEW to R.string.pages_chat_preview,
    PageMsg.CHAT_PREVIEW_PLAIN to R.string.pages_chat_preview_plain,
    PageMsg.NOTICE_FROM to R.string.pages_notice_from,
    PageMsg.CONFLICT_WARNING to R.string.pages_conflict_warning,
    PageMsg.NOT_SENT_TO to R.string.pages_not_sent_to,
    PageMsg.NOT_SENT_TITLE to R.string.pages_not_sent_title,
    PageMsg.TRY_AGAIN to R.string.pages_try_again,
    PageMsg.REPORT_TITLE to R.string.pages_report_title,
    PageMsg.REPORT_PAGE to R.string.pages_report_page,
    PageMsg.REPORT_FROM to R.string.pages_report_from,
    PageMsg.REPORT_WHAT_SENT to R.string.pages_report_what_sent,
    PageMsg.REPORT_NO_FACTS to R.string.pages_report_no_facts,
    PageMsg.REPORT_PROMPT to R.string.pages_report_prompt,
    PageMsg.SEND_REPORT to R.string.pages_send_report,
    PageMsg.BLOCK_TITLE to R.string.pages_block_title,
    PageMsg.BLOCK_THIS_AUTHOR to R.string.pages_block_this_author,
    PageMsg.BLOCK_THIS_AUTHOR_NOTE to R.string.pages_block_this_author_note,
    PageMsg.BLOCK_CONTACT to R.string.pages_block_contact,
    PageMsg.BLOCK_CONTACT_NOTE to R.string.pages_block_contact_note,
    PageMsg.BLOCK_DONE to R.string.pages_block_done,
    PageMsg.DELETE_ASK_TITLE to R.string.pages_delete_ask_title,
    PageMsg.DELETE_ASK_BODY to R.string.pages_delete_ask_body,
    PageMsg.DELETE_DONE to R.string.pages_delete_done,
    PageMsg.PASS_ON_TITLE to R.string.pages_pass_on_title,
    PageMsg.PASS_ON_EMPTY to R.string.pages_pass_on_empty,
    PageMsg.PASS_ON_DONE to R.string.pages_pass_on_done,
    PageMsg.SETTINGS_SPACE to R.string.settings_pages_space,
    PageMsg.DELETE_ALL to R.string.pages_delete_all,
    PageMsg.DELETE_ALL_ASK to R.string.pages_delete_all_ask,
    PageMsg.DELETED_ALL to R.string.pages_deleted_all,
    PageMsg.COULD_NOT_DELETE to R.string.pages_could_not_delete,
    PageMsg.ERROR_BAD_REQUEST to R.string.pages_error_bad_request,
    PageMsg.ERROR_BAD_LABEL to R.string.pages_error_bad_label,
    PageMsg.ERROR_BAD_HEADER to R.string.pages_error_bad_header,
    PageMsg.ERROR_BAD_SIGNATURE to R.string.pages_error_bad_signature,
    PageMsg.ERROR_UNKNOWN_VERSION to R.string.pages_error_unknown_version,
    PageMsg.ERROR_CONFLICT to R.string.pages_error_conflict,
    PageMsg.ERROR_SPACE_FULL to R.string.pages_error_space_full,
    PageMsg.ERROR_NOT_FOUND to R.string.pages_error_not_found,
    PageMsg.ERROR_NOT_OWN to R.string.pages_error_not_own,
    PageMsg.ERROR_GONE to R.string.pages_error_gone,
    PageMsg.ERROR_BLOCKED to R.string.pages_error_blocked,
    PageMsg.ERROR_BAD_CHAT to R.string.pages_error_bad_chat,
    PageMsg.ERROR_STORAGE to R.string.pages_error_storage,
    PageMsg.ERROR_KEY_DAMAGED to R.string.pages_error_key_damaged,
    PageMsg.ERROR_QUEUE_FULL to R.string.pages_error_queue_full,
    PageMsg.ERROR_ITEM_SPACE_FULL to R.string.pages_error_item_space_full,
    PageMsg.ERROR_TIMEOUT to R.string.pages_error_timeout,
    PageMsg.ERROR_NOT_SENT to R.string.pages_error_not_sent,
    PageMsg.ERROR_NETWORK to R.string.pages_error_network,
    PageMsg.ERROR_GENERIC to R.string.pages_error_generic,
    PageMsg.ERROR_UNKNOWN_COMMAND to R.string.pages_error_unknown_command,
    PageMsg.TAKEN_DOWN to R.string.pages_taken_down,
    PageMsg.ERROR_SHELF_FULL to R.string.pages_error_shelf_full,
    PageMsg.PERSON_PAGES to R.string.pages_person_pages,
    PageMsg.PERSON_PAGE_ONE to R.string.pages_person_page_one,
    PageMsg.PERSON_PAGE_MANY to R.string.pages_person_page_many,
    PageMsg.PERSON_NO_PAGES to R.string.pages_person_no_pages,
    PageMsg.BY_TITLE to R.string.pages_by_title,
    PageMsg.ASKING to R.string.pages_asking,
    PageMsg.NEWEST_AS_OF to R.string.pages_newest_as_of,
    PageMsg.NO_ANSWER to R.string.pages_no_answer,
    PageMsg.NO_ANSWER_HEARD to R.string.pages_no_answer_heard,
    PageMsg.ASK_AGAIN to R.string.pages_ask_again,
    PageMsg.PUBLISHED_DAY to R.string.pages_published_day,
    PageMsg.NOT_HERE to R.string.pages_not_here,
    PageMsg.ROW_NEW_VERSION to R.string.pages_row_new_version,
    PageMsg.WAITING_PHONE to R.string.pages_waiting_phone,
    PageMsg.LOADING to R.string.pages_loading,
    PageMsg.EMPTY_SHELF to R.string.pages_empty_shelf,
    PageMsg.NO_LONGER_PUBLISHES to R.string.pages_no_longer_publishes,
    PageMsg.VIEWER_NEWEST_AS_OF to R.string.pages_viewer_newest_as_of,
    PageMsg.VIEWER_OLDER_NOT_HERE to R.string.pages_viewer_older_not_here,
    PageMsg.ALSO_PUBLISH to R.string.pages_also_publish,
    PageMsg.SHARE_NOTE to R.string.pages_share_note,
    PageMsg.NO_CHAT_NOTE to R.string.pages_no_chat_note,
    PageMsg.PUBLISH to R.string.pages_publish,
    PageMsg.SHARED_VERSION_NOTE to R.string.pages_shared_version_note,
    PageMsg.PUBLISH_CONTACTS to R.string.pages_publish_contacts,
    PageMsg.STOP_PUBLISHING to R.string.pages_stop_publishing,
    PageMsg.STOP_PUBLISHING_TITLE to R.string.pages_stop_publishing_title,
    PageMsg.STOP_PUBLISHING_BODY to R.string.pages_stop_publishing_body,
    PageMsg.YOUR_PAGES to R.string.pages_your_pages,
    PageMsg.FOR_ALL_CONTACTS to R.string.pages_for_all_contacts,
    PageMsg.ONLY_IN_CHATS to R.string.pages_only_in_chats,
    PageMsg.STATUS_TAKEN_DOWN to R.string.pages_status_taken_down,
    PageMsg.NO_VISITS_NOTE to R.string.pages_no_visits_note,
    PageMsg.DELETE_ALL_ASK_SHARED to R.string.pages_delete_all_ask_shared,
)

internal interface PageTexts {
    fun text(id: PageMsg, vararg args: Any): String
}

internal class ResourcePageTexts(private val resources: Resources) : PageTexts {
    override fun text(id: PageMsg, vararg args: Any): String =
        resources.getString(PAGE_STRINGS.getValue(id), *args)
}

internal object PageModel {
    const val HTML_LIMIT = 65_536
    const val SPACE_LIMIT = 16_777_216L
    const val COUNT_LIMIT = 256
    const val BLOCK_LIMIT = 512
    const val TITLE_MAX_BYTES = 80
    const val NAME_MAX_BYTES = 64
    const val LABEL_MAX_BYTES = 32
    const val DATE_PATTERN = "d MMM yyyy"
    const val NAME_SHOWN_MAX = 32

    /** Palette of the made-page editor: the first is chosen to start. */
    val COLOURS = listOf("#F8FAFA", "#FDEBDD", "#E7F3EF", "#E8EEF9", "#F5EAF5", "#FFF4C2")

    private val LABEL_RE = Regex("^[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?$")
    private const val LABEL_ALPHABET = "abcdefghijklmnopqrstuvwxyz0123456789"
    const val NEW_LABEL_LENGTH = 16

    /** A fresh random label for a new page: 16 characters a-z0-9 from SecureRandom. */
    fun newLabel(random: SecureRandom = SecureRandom()): String = buildString(NEW_LABEL_LENGTH) {
        repeat(NEW_LABEL_LENGTH) { append(LABEL_ALPHABET[random.nextInt(LABEL_ALPHABET.length)]) }
    }

    /** Invisible and direction-changing characters refused in titles and names (same list as nearby.rs). */
    private fun refusedInName(cp: Int): Boolean =
        cp == 0x00AD || cp == 0x034F || cp == 0x061C || cp in 0x115F..0x1160 || cp in 0x17B4..0x17B5 ||
            cp in 0x180B..0x180F || cp in 0x200B..0x200F || cp in 0x2028..0x202E || cp in 0x2060..0x206F ||
            cp == 0x2800 || cp == 0x3164 || cp in 0xFE00..0xFE0F || cp == 0xFEFF || cp == 0xFFA0 ||
            cp in 0xFFF0..0xFFFB || cp in 0x1BCA0..0x1BCA3 || cp in 0x1D173..0x1D17A || cp in 0xE0000..0xE0FFF

    /** Circled, enclosed and squared letters/digits, which could look like a checked name. */
    private fun enclosed(cp: Int): Boolean =
        cp in 0x2460..0x24FF || cp in 0x2776..0x2793 || cp in 0x3200..0x33FF || cp in 0x1F100..0x1F1FF

    /** Decision 7: letters, marks and digits of any script, single spaces, hyphen and plain apostrophe. */
    fun nameAllowed(name: String): Boolean {
        if (name.isEmpty()) return true
        if (name.toByteArray(Charsets.UTF_8).size > NAME_MAX_BYTES) return false
        if (name != name.trim() || "  " in name) return false
        var i = 0
        while (i < name.length) {
            val cp = name.codePointAt(i)
            i += Character.charCount(cp)
            val type = Character.getType(cp)
            val ok = when {
                cp == ' '.code || cp == '-'.code || cp == '\''.code -> true
                Character.isISOControl(cp) || refusedInName(cp) || enclosed(cp) -> false
                type == Character.UPPERCASE_LETTER.toInt() || type == Character.LOWERCASE_LETTER.toInt() ||
                    type == Character.TITLECASE_LETTER.toInt() || type == Character.MODIFIER_LETTER.toInt() ||
                    type == Character.OTHER_LETTER.toInt() || type == Character.DECIMAL_DIGIT_NUMBER.toInt() ||
                    type == Character.LETTER_NUMBER.toInt() || type == Character.OTHER_NUMBER.toInt() ||
                    type == Character.NON_SPACING_MARK.toInt() || type == Character.COMBINING_SPACING_MARK.toInt() ||
                    type == Character.ENCLOSING_MARK.toInt() -> true
                else -> false
            }
            if (!ok) return false
        }
        return true
    }

    /** Decision 8: title 1..80 UTF-8 bytes, no controls and no invisible/direction-changing characters. */
    fun titleAllowed(title: String): Boolean {
        if (title.isEmpty()) return false
        if (title.toByteArray(Charsets.UTF_8).size > TITLE_MAX_BYTES) return false
        var i = 0
        while (i < title.length) {
            val cp = title.codePointAt(i)
            i += Character.charCount(cp)
            if (Character.isISOControl(cp) || refusedInName(cp)) return false
        }
        val clean = title.trim()
        return clean.isNotEmpty()
    }

    fun labelAllowed(label: String): Boolean =
        label.isEmpty() || (label.toByteArray(Charsets.US_ASCII).size <= LABEL_MAX_BYTES && LABEL_RE.matches(label))

    /** Escapes text for the fixed made-page template. */
    fun escapeHtml(raw: String): String = buildString(raw.length) {
        for (ch in raw) when (ch) {
            '&' -> append("&amp;")
            '<' -> append("&lt;")
            '>' -> append("&gt;")
            '"' -> append("&quot;")
            '\'' -> append("&#39;")
            else -> append(ch)
        }
    }

    const val PICTURE_PREFIX = "data:image/jpeg;base64,"
    const val PICTURE_AIM_BYTES = 40 * 1024
    const val PICTURE_MIN_BUDGET = 2 * 1024

    fun pictureDataUrl(jpeg: ByteArray): String =
        PICTURE_PREFIX + Base64.getEncoder().encodeToString(jpeg)

    /**
     * The fixed made-page HTML: escaped title and text, line breaks, chosen colour, no script. An optional
     * picture is a clean JPEG shown above the text as a data: URI (the viewer allows only data: images).
     */
    fun madeHtml(title: String, text: String, colour: String, pictureJpeg: ByteArray? = null): ByteArray =
        madeHtmlWithUrl(title, text, colour, pictureJpeg?.let(::pictureDataUrl))

    fun madeHtmlWithPictureUrl(title: String, text: String, colour: String, pictureDataUrl: String?): ByteArray =
        madeHtmlWithUrl(title, text, colour, pictureDataUrl)

    private fun madeHtmlWithUrl(title: String, text: String, colour: String, pictureDataUrl: String?): ByteArray {
        val safeColour = colour.takeIf { it in COLOURS } ?: COLOURS.first()
        val safeTitle = escapeHtml(title.trim())
        val safeText = escapeHtml(text.replace("\r\n", "\n").replace('\r', '\n')).replace("\n", "<br>")
        val image = if (pictureDataUrl == null) ""
        else "<img src=\"$pictureDataUrl\" alt=\"\" style=\"display:block;max-width:100%;height:auto;margin:0 0 18px;border-radius:12px\">"
        val html = "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>$safeTitle</title>" +
            "<style>html,body{margin:0;padding:0;background:$safeColour;color:#0B3038;" +
            "font-family:system-ui,-apple-system,sans-serif}main{max-width:720px;margin:0 auto;padding:28px 20px}" +
            "h1{font-size:28px;line-height:1.2;margin:0 0 16px}p{font-size:17px;line-height:1.5;margin:0}</style>" +
            "</head><body><main><h1>$safeTitle</h1>$image<p>$safeText</p></main></body></html>"
        return html.toByteArray(Charsets.UTF_8)
    }

    /** The largest JPEG byte count whose base64 still keeps the whole made page within [targetBytes]. */
    fun pictureBudget(title: String, text: String, colour: String, targetBytes: Int): Int {
        val base = madeHtmlWithUrl(title, text, colour, PICTURE_PREFIX).size
        val room = targetBytes - base
        if (room < 4) return 0
        var n = (room / 4) * 3
        while (n > 0 && base + 4 * ((n + 2) / 3) > targetBytes) n--
        return n.coerceAtLeast(0)
    }

    fun utf8Bytes(text: String): Int = text.toByteArray(Charsets.UTF_8).size

    fun kb(bytes: Int): Int = maxOf(1, (bytes + 1023) / 1024)

    fun sizeLine(bytes: Int, texts: PageTexts): String = texts.text(PageMsg.SIZE, kb(bytes))

    fun tooLarge(bytes: Int, texts: PageTexts): String? =
        if (bytes > HTML_LIMIT) texts.text(PageMsg.TOO_LARGE) else null

    /** Shortens a name for the native bar, keeping its suffix intact (decision 8). */
    fun shorten(raw: String, max: Int = NAME_SHOWN_MAX): String {
        val clean = PageHtml.cleanLine(raw, 200)
        if (clean.codePointCount(0, clean.length) <= max) return clean
        val cut = clean.substring(0, clean.offsetByCodePoints(0, max)).trimEnd()
        return "$cut…"
    }

    /**
     * The author line and the Passed on line (rule 8 and decision 8). [item] is already named for this chat;
     * [savedName] is the app's own saved contact name for a valid contact claim. It is never taken from the
     * engine, so a contact without a pairing record or a removed contact falls back to "Calls itself …".
     */
    fun authorLines(item: PageItem, texts: PageTexts, savedName: String? = item.claimName): PageAuthorLines {
        if (item.own) return PageAuthorLines(texts.text(PageMsg.BY_YOU))
        val primary = when {
            item.claim == "contact" && !savedName.isNullOrBlank() ->
                texts.text(PageMsg.BY_CONTACT, shorten(savedName))
            item.name.isBlank() -> texts.text(PageMsg.CALLS_ITSELF_NOTHING)
            else -> texts.text(PageMsg.CALLS_ITSELF, shorten(item.name))
        }
        val sender = when {
            item.mine -> texts.text(PageMsg.YOU_WORD)
            else -> item.peerName.takeIf { it.isNotBlank() }?.let { shorten(it, 48) }
        }
        val passed = if (sender == null) null
        else if (item.claim == "contact" && item.claimContact != null && item.claimContact == item.authorId) null
        else texts.text(PageMsg.PASSED_ON_BY, sender)
        return PageAuthorLines(primary, passed)
    }

    /** The status line under a page bubble (contract D and the item states). */
    fun statusLine(item: PageItem, texts: PageTexts): String {
        if (item.gone) return texts.text(PageMsg.TAKEN_DOWN)
        if (item.replaced) return texts.text(PageMsg.REPLACED_BY_NEWER)
        if (item.reason == "page_future") return texts.text(PageMsg.STATUS_FUTURE)
        val percent = item.progress.coerceIn(0, 100)
        return if (item.mine) when {
            item.state == "waiting" -> texts.text(PageMsg.STATUS_WAITING)
            item.state == "sending" -> texts.text(PageMsg.STATUS_SENDING, percent)
            item.state == "sent" -> if (item.recipientsTotal > 0 && item.sentCount in 0 until item.recipientsTotal)
                texts.text(PageMsg.STATUS_SENT_N_OF_M, item.sentCount, item.recipientsTotal)
            else texts.text(PageMsg.STATUS_SENT)
            item.state == "failed" && item.reason == "no_room" -> texts.text(PageMsg.STATUS_NO_ROOM, item.peerName)
            item.state == "failed" && item.reason == "expired" -> texts.text(PageMsg.STATUS_EXPIRED)
            item.state == "failed" -> texts.text(PageMsg.STATUS_NOT_SENT)
            else -> texts.text(PageMsg.STATUS_WAITING)
        } else when {
            item.state == "receiving" -> texts.text(PageMsg.STATUS_RECEIVING, percent)
            item.state == "paused" -> texts.text(PageMsg.STATUS_PAUSED, item.peerName)
            // An incoming page that arrived stands without a line under it (main thread, 1 Jan 2027).
            item.state == "received" -> ""
            item.state == "failed" && item.reason in setOf("gave_up", "expired") ->
                texts.text(PageMsg.STATUS_FAILED_ASK, item.peerName)
            item.state == "failed" -> texts.text(PageMsg.STATUS_FAILED)
            else -> ""
        }
    }

    fun date(ms: Long, locale: Locale = Locale.getDefault(), zone: ZoneId = ZoneId.systemDefault()): String =
        DateTimeFormatter.ofPattern(DATE_PATTERN, locale).withZone(zone).format(Instant.ofEpochMilli(ms))

    fun pageDateLine(publishMs: Long, texts: PageTexts, locale: Locale = Locale.getDefault(),
                     zone: ZoneId = ZoneId.systemDefault()): String =
        texts.text(PageMsg.DATE, date(publishMs, locale, zone))

    fun publishedLine(publishMs: Long, texts: PageTexts, locale: Locale = Locale.getDefault(),
                      zone: ZoneId = ZoneId.systemDefault()): String =
        texts.text(PageMsg.PUBLISHED, date(publishMs, locale, zone))

    fun endsLine(endMs: Long, texts: PageTexts, locale: Locale = Locale.getDefault(),
                 zone: ZoneId = ZoneId.systemDefault()): String? =
        if (endMs <= 0) null else texts.text(PageMsg.ENDS, date(endMs, locale, zone))

    fun chatPreview(title: String?, texts: PageTexts): String {
        val clean = PageHtml.cleanLine(title.orEmpty(), 80)
        return if (clean.isEmpty()) texts.text(PageMsg.CHAT_PREVIEW_PLAIN)
        else texts.text(PageMsg.CHAT_PREVIEW, clean)
    }

    /** Contract error codes to plain fixed English; never shows the raw error. */
    fun errorText(error: String?, texts: PageTexts): String {
        val e = error.orEmpty().trim()
        return when {
            e == "node is stopped" || e.startsWith("Start the network") -> texts.text(PageMsg.ERROR_NETWORK)
            e.startsWith("page_too_large") -> texts.text(PageMsg.TOO_LARGE)
            e.startsWith("page_bad_title") -> texts.text(PageMsg.TITLE_PROBLEM)
            e.startsWith("page_bad_name") -> texts.text(PageMsg.NAME_PROBLEM)
            e.startsWith("page_bad_request") -> texts.text(PageMsg.ERROR_BAD_REQUEST)
            e.startsWith("page_bad_label") -> texts.text(PageMsg.ERROR_BAD_LABEL)
            e.startsWith("page_bad_header") -> texts.text(PageMsg.ERROR_BAD_HEADER)
            e.startsWith("page_bad_signature") -> texts.text(PageMsg.ERROR_BAD_SIGNATURE)
            e.startsWith("page_unknown_version") -> texts.text(PageMsg.ERROR_UNKNOWN_VERSION)
            e.startsWith("page_from_future") -> texts.text(PageMsg.STATUS_FUTURE)
            e.startsWith("page_conflict") -> texts.text(PageMsg.ERROR_CONFLICT)
            e.startsWith("page_space_full") -> texts.text(PageMsg.ERROR_SPACE_FULL)
            e.startsWith("page_not_found") -> texts.text(PageMsg.ERROR_NOT_FOUND)
            e.startsWith("page_not_own") -> texts.text(PageMsg.ERROR_NOT_OWN)
            e.startsWith("page_gone") -> texts.text(PageMsg.ERROR_GONE)
            e.startsWith("page_blocked") -> texts.text(PageMsg.ERROR_BLOCKED)
            e.startsWith("page_bad_chat") -> texts.text(PageMsg.ERROR_BAD_CHAT)
            e.startsWith("page_storage") -> texts.text(PageMsg.ERROR_STORAGE)
            e.startsWith("page_key_damaged") -> texts.text(PageMsg.ERROR_KEY_DAMAGED)
            e.startsWith("page_shelf_full") -> texts.text(PageMsg.ERROR_SHELF_FULL)
            e.startsWith("item_queue_full") -> texts.text(PageMsg.ERROR_QUEUE_FULL)
            e.startsWith("item_space_full") -> texts.text(PageMsg.ERROR_ITEM_SPACE_FULL)
            e.startsWith("item_timeout") -> texts.text(PageMsg.ERROR_TIMEOUT)
            e.startsWith("item_") -> texts.text(PageMsg.ERROR_NOT_SENT)
            e.contains("unknown field") || e.contains("unknown variant") || e.contains("unknown command") ->
                texts.text(PageMsg.ERROR_UNKNOWN_COMMAND)
            e.startsWith("page_") -> texts.text(PageMsg.ERROR_GENERIC)
            else -> texts.text(PageMsg.ERROR_GENERIC)
        }
    }

    fun spaceText(bytes: Long, texts: PageTexts): String =
        texts.text(PageMsg.SETTINGS_SPACE, PhotoModel.sizeWords(bytes.coerceAtLeast(0)))

    data class PageLink(val pageKey: String, val label: String)

    /** What a newer read of an open page means for the viewer. */
    enum class PageOpenUpdate { NONE, NEW_VERSION, GONE }

    /**
     * Compare a fresh read with what the viewer already has. A take-down replaces the page at once; a
     * strictly higher live version waits behind "New version" in the bar.
     */
    fun openUpdate(sentVersion: Long, sentGone: Boolean, read: PageRead): PageOpenUpdate = when {
        !read.present -> PageOpenUpdate.NONE
        read.gone && !sentGone -> PageOpenUpdate.GONE
        !read.gone && read.version > sentVersion -> PageOpenUpdate.NEW_VERSION
        else -> PageOpenUpdate.NONE
    }

    /**
     * Outgoing item rows of a gone page: a second chat's gone notice is refused as gone (the page is
     * already gone there), which counts as delivered, not failed.
     */
    fun pageRowState(own: Boolean, gone: Boolean, state: String, reason: String?): Pair<String, String?> =
        if (own && gone && state == "failed" && (reason == "refused" || reason == "gone")) "sent" to null
        else state to reason

    /** The browser address shown in the link dialog, with the host span to draw bold. */
    data class BrowserAddress(val text: String, val hostStart: Int, val hostEnd: Int)

    /** Open in the browser dialog ignores taps for the first 500 ms after it opens (review L3). */
    const val OPEN_GUARD_MS = 500L
    fun openTapAllowed(shownAtMs: Long, tapAtMs: Long): Boolean = tapAtMs - shownAtMs >= OPEN_GUARD_MS

    /** The warning shown in the viewer and bubble when two different versions arrived for one page. */
    fun conflictWarning(conflict: Boolean, texts: PageTexts): String? =
        if (conflict) texts.text(PageMsg.CONFLICT_WARNING) else null

    /** "Not sent to: …" with the chat names, for the failed list of page_publish and page_take_down. */
    fun failedLine(failed: List<PageFailed>, names: Map<String, String>, texts: PageTexts): String {
        val labels = failed.map { entry ->
            names[entry.key]?.takeIf { it.isNotBlank() } ?: SavedMessages.shortId(entry.key)
        }
        return texts.text(PageMsg.NOT_SENT_TO, labels.joinToString(", "))
    }

    /** The hold menu of a page bubble: never Block on one's own page (review L4). */
    fun pageBubbleMenu(own: Boolean): List<PageMenuEntry> {
        val out = mutableListOf(PageMenuEntry(R.id.pages_report, R.string.pages_report))
        if (!own) out += PageMenuEntry(R.id.pages_bubble_block, R.string.pages_block)
        out += PageMenuEntry(R.id.pages_delete, R.string.pages_delete)
        return out
    }

    /** One entry of the viewer's ⋮ menu (Report first on others; own gone pages offer New version and Delete). */
    data class PageMenuEntry(val id: Int, val label: Int)

    fun pageMenu(own: Boolean, gone: Boolean, updates: Boolean, shared: Boolean = false): List<PageMenuEntry> {
        if (own) {
            if (!gone) {
                val out = mutableListOf(PageMenuEntry(R.id.pages_pass_on, R.string.pages_pass_on))
                out += if (shared) PageMenuEntry(R.id.pages_stop_publishing, R.string.pages_stop_publishing)
                else PageMenuEntry(R.id.pages_publish_contacts, R.string.pages_publish_contacts)
                if (updates) {
                    out += PageMenuEntry(R.id.pages_new_version, R.string.pages_new_version)
                    out += PageMenuEntry(R.id.pages_take_down, R.string.pages_take_down)
                }
                return out
            }
            val out = mutableListOf<PageMenuEntry>()
            if (updates) out += PageMenuEntry(R.id.pages_new_version, R.string.pages_new_version)
            out += PageMenuEntry(R.id.pages_delete, R.string.pages_delete)
            return out
        }
        val out = mutableListOf(
            PageMenuEntry(R.id.pages_report, R.string.pages_report),
            PageMenuEntry(R.id.pages_block, R.string.pages_block),
        )
        if (!gone) out += PageMenuEntry(R.id.pages_pass_on, R.string.pages_pass_on)
        out += PageMenuEntry(R.id.pages_delete, R.string.pages_delete)
        return out
    }

    /** Strict pathweft:page/1/<64 hex>/<label> parse (contract A); home ends in `/`. */
    fun parsePageLink(raw: String): PageLink? {
        val prefix = "pathweft:page/1/"
        if (!raw.startsWith(prefix)) return null
        val rest = raw.substring(prefix.length)
        if (rest.length < 65 || rest[64] != '/' || rest.contains('?') || rest.contains('#')) return null
        val key = rest.substring(0, 64)
        val label = rest.substring(65)
        if (!key.all { it in "0123456789abcdef" }) return null
        if (!labelAllowed(label)) return null
        return PageLink(key, label)
    }

    private fun idnHost(host: String): String? = try {
        if (host.startsWith("[") && host.endsWith("]")) host.lowercase()
        else java.net.IDN.toASCII(host, java.net.IDN.ALLOW_UNASSIGNED).lowercase()
    } catch (_: Exception) { null }

    /**
     * The full http/https address for the browser dialog, with the host in its ASCII (IDN) form as
     * plain text; null for every other scheme or a malformed address. Never shortened.
     */
    fun browserAddressParts(raw: String): BrowserAddress? {
        if (raw.isEmpty()) return null
        var i = 0
        while (i < raw.length) {
            val cp = raw.codePointAt(i)
            i += Character.charCount(cp)
            if (Character.isWhitespace(cp) || Character.isISOControl(cp) || refusedInName(cp)) return null
        }
        val colon = raw.indexOf("://")
        if (colon <= 0) return null
        val scheme = raw.substring(0, colon).lowercase()
        if (scheme != "http" && scheme != "https") return null
        val rest = raw.substring(colon + 3)
        var authority = rest
        var after = ""
        val slash = rest.indexOf('/')
        val q = rest.indexOf('?')
        val h = rest.indexOf('#')
        val cut = listOf(slash, q, h).filter { it >= 0 }.minOrNull()
        if (cut != null) {
            authority = rest.substring(0, cut)
            after = rest.substring(cut)
        }
        if (authority.isEmpty()) return null
        // A user part ("user@host") is refused: the browser dialog never hides who the address belongs to.
        if (authority.contains('@')) return null
        var hostPort = authority
        if (hostPort.isEmpty()) return null
        var host = hostPort
        var port = ""
        if (hostPort.startsWith("[")) {
            val close = hostPort.indexOf(']')
            if (close < 0) return null
            host = hostPort.substring(0, close + 1)
            port = hostPort.substring(close + 1)
        } else {
            val c = hostPort.lastIndexOf(':')
            if (c >= 0) {
                host = hostPort.substring(0, c)
                port = hostPort.substring(c)
            }
        }
        if (port.isNotEmpty() && !(port.startsWith(":") && port.length in 2..6 && port.drop(1).all { it.isDigit() })) return null
        if (host.isEmpty()) return null
        val ascii = idnHost(host) ?: return null
        if (ascii.isEmpty()) return null
        val text = "$scheme://$ascii$port$after"
        val start = scheme.length + 3
        return BrowserAddress(text, start, start + ascii.length)
    }

    fun browserAddress(raw: String): String? = browserAddressParts(raw)?.text

    /**
     * Pick the browser for a tapped http/https link: the person's default browser when it is usable
     * (neither Pathweft nor the system chooser, and among the matches), else the first match that is
     * not Pathweft or the system chooser.
     */
    fun browserPackage(self: String, defaultPackage: String?, matches: List<String>): String? {
        fun usable(pkg: String?) = !pkg.isNullOrBlank() && pkg != self && pkg != "android"
        val preferred = defaultPackage?.takeIf { usable(it) && it in matches }
        return preferred ?: matches.firstOrNull { usable(it) }
    }

    /** The app's own saved name for a contact, or null when there is no saved name (no pairing record, removed). */
    fun savedContactName(contact: String?, names: Map<String, String>): String? =
        contact?.let { names[it] }?.takeIf { it.isNotBlank() }

    /** Row states where a page not yet stored on this phone still has a visible bubble (arriving, waiting, paused, failed). */
    private val PAGE_OPEN_STATES = setOf("receiving", "waiting", "sending", "paused", "failed")

    /**
     * True when a page bubble may be shown: the page is stored on this phone, or its item row is still
     * arriving, waiting, paused or failed. The engine keeps page item rows dropped (state received or
     * sent) after a local delete or block and gives no separate "deleted here" mark, so absence from
     * `page_list` plus the row state decides (docs/pages-design.md D).
     */
    fun pageBubbleVisible(item: PageItem): Boolean = item.present || item.state in PAGE_OPEN_STATES

    /**
     * One bubble per page (page key + label) from one sender (the item's sender, own or other): only the
     * newest row is kept, in its own place in the list; older rows of that page from that sender are
     * hidden. A page passed on by another person stays its own bubble. Hidden rows are never deleted.
     * The newest row is the higher version, then the later row.
     */
    fun visiblePages(items: List<PageItem>): List<PageItem> {
        val newest = HashMap<String, Int>()
        for (index in items.indices) {
            val item = items[index]
            val sender = if (item.mine) "own" else "other:" + item.authorId
            val key = sender + "\u0000" + item.pageKey + "\u0000" + item.label
            val old = newest[key]
            if (old == null || newerPageRow(item, items[old])) newest[key] = index
        }
        val keep = newest.values.toSet()
        return items.filterIndexed { index, item -> index in keep && pageBubbleVisible(item) }
    }

    private fun newerPageRow(candidate: PageItem, current: PageItem): Boolean =
        candidate.version > current.version ||
            (candidate.version == current.version && candidate.createdMs >= current.createdMs)

    /** Resolves the sender and claimed contact names for one chat, as the bubble and viewer bar show them. */
    fun enrich(items: List<PageItem>, chatId: String, group: Boolean, chatName: String?, names: Map<String, String>,
               me: String): List<PageItem> = items.map { item ->
        val peer = when {
            // The line under an own page names who it waits for; a group has no single phone.
            item.mine && group -> ""
            group -> ChatModel.name(item.authorId, names[item.authorId])
            else -> ChatModel.name(chatId, chatName)
        }
        val claimed = if (item.claim == "contact") item.claimContact?.let { contact ->
            if (contact == me) "you" else savedContactName(contact, names)
        } else null
        item.copy(peerName = peer, claimName = claimed)
    }

    // Parsing the contract JSON (part C).

    fun optNonEmpty(obj: JSONObject, field: String): String? =
        obj.optString(field).takeIf { it.isNotEmpty() && !obj.isNull(field) }

    private fun decodeBase64(raw: String?): ByteArray? = try {
        if (raw == null) null else Base64.getDecoder().decode(raw)
    } catch (_: Exception) { null }

    fun parseCanSend(result: JSONObject, group: Boolean): ItemCanSend {
        val kindsArray = result.optJSONArray("kinds")
        val kinds = if (kindsArray == null) emptyList()
            else List(kindsArray.length()) { kindsArray.optString(it) }.filter { it.isNotEmpty() }
        return ItemCanSend(
            kinds = kinds,
            nodeOk = result.optBoolean("node_ok", true),
            nodeReason = optNonEmpty(result, "node_reason"),
            nearby = result.optBoolean("nearby", false),
            membersNearby = result.optInt("members_nearby", 0),
            group = group,
        )
    }

    fun parseListRow(row: JSONObject): PageListRow = PageListRow(
        pageKey = row.optString("page_key"),
        label = row.optString("label"),
        title = PageHtml.cleanLine(row.optString("title"), 80),
        name = PageHtml.cleanLine(row.optString("name"), 64),
        version = row.optLong("version"),
        publishMs = row.optLong("publish_ms"),
        endMs = row.optLong("end_ms"),
        gone = row.optBoolean("gone"),
        own = row.optBoolean("own"),
        size = row.optInt("size"),
        claim = row.optString("claim").ifEmpty { "none" },
        claimContact = optNonEmpty(row, "claim_contact"),
        blocked = row.optBoolean("blocked"),
        conflict = row.optBoolean("conflict"),
        shared = row.optBoolean("shared"),
    )

    fun parseRead(result: JSONObject): PageRead {
        val present = result.optBoolean("present")
        if (!present) return PageRead(
            pageKey = result.optString("page_key"), label = result.optString("label"),
            present = false, blocked = result.optBoolean("blocked"),
            pageRevision = result.optLong("page_revision"),
        )
        return PageRead(
            pageKey = result.optString("page_key"), label = result.optString("label"), present = true,
            blocked = result.optBoolean("blocked"), own = result.optBoolean("own"), gone = result.optBoolean("gone"),
            version = result.optLong("version"), publishMs = result.optLong("publish_ms"),
            endMs = result.optLong("end_ms"), title = PageHtml.cleanLine(result.optString("title"), 80),
            name = PageHtml.cleanLine(result.optString("name"), 64), size = result.optInt("size"),
            htmlSha256 = result.optString("html_sha256"),
            claim = result.optString("claim").ifEmpty { "none" },
            claimContact = optNonEmpty(result, "claim_contact"),
            conflict = result.optBoolean("conflict"),
            header = decodeBase64(optNonEmpty(result, "header")),
            html = if (result.optBoolean("gone") || result.isNull("html")) null
            else decodeBase64(result.optString("html")),
            pageRevision = result.optLong("page_revision"),
        )
    }

    fun parsePublish(result: JSONObject): PagePublish {
        val sent = mutableListOf<PageSent>()
        val rows = result.optJSONArray("sent") ?: JSONArray()
        for (i in 0 until rows.length()) {
            val row = rows.optJSONObject(i) ?: continue
            val group = row.has("group") && !row.isNull("group")
            val key = if (group) row.optString("group") else row.optString("contact")
            sent += PageSent(key, group, row.optString("id"), row.optLong("revision"))
        }
        val failed = mutableListOf<PageFailed>()
        val failedRows = result.optJSONArray("failed") ?: JSONArray()
        for (i in 0 until failedRows.length()) {
            val row = failedRows.optJSONObject(i) ?: continue
            val group = row.has("group") && !row.isNull("group")
            val key = if (group) row.optString("group") else row.optString("contact")
            failed += PageFailed(key, group, row.optString("error"))
        }
        return PagePublish(
            pageKey = result.optString("page_key"), label = result.optString("label"),
            version = result.optLong("version"), publishMs = result.optLong("publish_ms"),
            size = result.optInt("size"), htmlSha256 = result.optString("html_sha256"),
            header = decodeBase64(optNonEmpty(result, "header")), sent = sent, failed = failed,
            pageRevision = result.optLong("page_revision"), shared = result.optBoolean("shared"),
        )
    }

    fun parseShare(result: JSONObject): PageShare =
        PageShare(shared = result.optBoolean("shared"), pageRevision = result.optLong("page_revision"))

    fun parseVisit(result: JSONObject): PageVisit =
        PageVisit(sent = result.optString("sent"), pageRevision = result.optLong("page_revision"))

    fun parseShelf(result: JSONObject): PageShelf {
        val entries = mutableListOf<PageShelfEntry>()
        val rows = result.optJSONArray("pages") ?: JSONArray()
        for (i in 0 until rows.length()) {
            val row = rows.optJSONObject(i) ?: continue
            entries += PageShelfEntry(
                label = row.optString("label"),
                title = PageHtml.cleanLine(row.optString("title"), 80),
                version = row.optLong("version"),
                publishMs = row.optLong("publish_ms"),
                endMs = row.optLong("end_ms"),
                gone = row.optBoolean("gone"),
                have = row.optLong("have"),
            )
        }
        val ask = result.optJSONObject("ask")?.let { a ->
            PageShelfAsk(
                label = if (a.has("label") && !a.isNull("label")) a.optString("label") else null,
                askedMs = a.optLong("asked_ms"),
                sent = a.optString("sent"),
                percent = if (a.has("percent") && !a.isNull("percent")) a.optInt("percent") else null,
                problem = optNonEmpty(a, "problem"),
            )
        }
        return PageShelf(
            contact = result.optString("contact"),
            pageKey = optNonEmpty(result, "page_key"),
            heardMs = if (result.has("heard_ms") && !result.isNull("heard_ms")) result.optLong("heard_ms") else null,
            pages = entries,
            ask = ask,
            pageRevision = result.optLong("page_revision"),
        )
    }

    fun parseSpace(result: JSONObject): PageSpace = PageSpace(
        used = result.optLong("used"), limit = result.optLong("limit", SPACE_LIMIT),
        count = result.optInt("count"), countLimit = result.optInt("count_limit", COUNT_LIMIT),
        htmlLimit = result.optInt("html_limit", HTML_LIMIT), blocks = result.optInt("blocks"),
        blocksLimit = result.optInt("blocks_limit", BLOCK_LIMIT),
    )

    // E-148 V: a contact's published list (page_shelf), its rows, top line and opening.

    const val ASK_NEARBY_MS = 20_000L
    const val ASK_INTERNET_MS = 60_000L

    fun askTimeoutMs(sent: String): Long = if (sent == "nearby") ASK_NEARBY_MS else ASK_INTERNET_MS

    fun askExpired(ask: PageShelfAsk, nowMs: Long): Boolean = nowMs - ask.askedMs >= askTimeoutMs(ask.sent)

    fun pageDay(ms: Long, times: NetworkTimes): String =
        DateTimeFormatter.ofPattern("d MMMM", times.locale).withZone(times.zone).format(Instant.ofEpochMilli(ms))

    /** The person's Pages row second line: empty when never heard, else the live count or "No pages for contacts". */
    fun personPagesSummary(shelf: PageShelf?, texts: PageTexts): String? {
        if (shelf == null || shelf.heardMs == null) return null
        val live = shelf.pages.count { !it.gone }
        return when {
            live == 0 -> texts.text(PageMsg.PERSON_NO_PAGES)
            live == 1 -> texts.text(PageMsg.PERSON_PAGE_ONE)
            else -> texts.text(PageMsg.PERSON_PAGE_MANY, live)
        }
    }

    /** The top line of "Pages by …" by time and the state of the open ask (20 s nearby, 60 s over the internet). */
    fun shelfTopLine(shelf: PageShelf?, name: String, nowMs: Long, times: NetworkTimes, texts: PageTexts): PageShelfTop {
        if (shelf == null) return PageShelfTop(texts.text(PageMsg.ASKING, name), false)
        val clock = PageClock(times, nowMs)
        val ask = shelf.ask
        if (ask != null && ask.problem == null && !askExpired(ask, nowMs)) {
            return PageShelfTop(texts.text(PageMsg.ASKING, name), false)
        }
        val heard = shelf.heardMs
        if (heard != null) {
            return if (ask != null && ask.problem == null) {
                PageShelfTop(texts.text(PageMsg.NO_ANSWER_HEARD, name, clock.dayTime(heard)), true)
            } else {
                PageShelfTop(texts.text(PageMsg.NEWEST_AS_OF, clock.topStamp(heard)), false)
            }
        }
        return PageShelfTop(texts.text(PageMsg.NO_ANSWER, name), true)
    }

    fun shelfProblemText(shelf: PageShelf?, name: String, texts: PageTexts): String? =
        when (shelf?.ask?.problem) {
            "space_full" -> texts.text(PageMsg.ERROR_SPACE_FULL)
            "future" -> texts.text(PageMsg.STATUS_FUTURE)
            "damaged" -> texts.text(PageMsg.ERROR_BAD_HEADER)
            "not_published" -> texts.text(PageMsg.NO_LONGER_PUBLISHES, name)
            else -> null
        }

    fun shelfEmptyText(shelf: PageShelf?, name: String, texts: PageTexts): String? =
        if (shelf != null && shelf.heardMs != null && shelf.pages.isEmpty()) texts.text(PageMsg.EMPTY_SHELF, name) else null

    private fun shelfRowStatus(row: PageShelfEntry, ask: PageShelfAsk?, name: String, texts: PageTexts): String? {
        if (row.gone) return texts.text(PageMsg.TAKEN_DOWN)
        val active = ask?.takeIf { it.problem == null && it.label == row.label }
        if (active != null) {
            if (active.sent == "waiting") return texts.text(PageMsg.WAITING_PHONE, name)
            val percent = active.percent
            if (percent != null) return texts.text(PageMsg.LOADING, percent.coerceIn(0, 100))
            return texts.text(PageMsg.WAITING_PHONE, name)
        }
        if (row.have >= row.version) return null
        return if (row.have <= 0) texts.text(PageMsg.NOT_HERE) else texts.text(PageMsg.ROW_NEW_VERSION)
    }

    fun shelfRows(shelf: PageShelf?, name: String, nowMs: Long, times: NetworkTimes, texts: PageTexts): List<PageShelfRowView> {
        if (shelf == null) return emptyList()
        val clock = PageClock(times, nowMs)
        return shelf.pages.map { row ->
            PageShelfRowView(
                row = row,
                title = PageHtml.cleanLine(row.title, 80).ifEmpty { texts.text(PageMsg.PAGE_WORD) },
                dateLine = texts.text(PageMsg.PUBLISHED_DAY, clock.day(row.publishMs)),
                statusLine = shelfRowStatus(row, shelf.ask, name, texts),
            )
        }
    }

    /**
     * Opening a row of the list: the newest copy opens at once; an older copy opens at once with the "newer version,
     * not here yet" line and asks for the newest in the background; a page not here asks and waits to open by itself.
     */
    fun shelfTap(row: PageShelfEntry, shelf: PageShelf?, nowMs: Long, times: NetworkTimes, texts: PageTexts): PageShelfOpen {
        val clock = PageClock(times, nowMs)
        val published = texts.text(PageMsg.PUBLISHED_DAY, clock.day(row.publishMs))
        val heard = shelf?.heardMs
        val newestLine = if (heard != null) {
            texts.text(PageMsg.VIEWER_NEWEST_AS_OF, published, clock.topStamp(heard))
        } else published
        return when {
            row.gone -> PageShelfOpen(open = true, ask = false, dateLine = newestLine)
            row.have >= row.version -> PageShelfOpen(open = true, ask = false, dateLine = newestLine)
            row.have > 0 -> PageShelfOpen(open = true, ask = true,
                dateLine = texts.text(PageMsg.VIEWER_OLDER_NOT_HERE, published))
            else -> PageShelfOpen(open = false, ask = true, dateLine = newestLine, waitForArrival = true)
        }
    }

    /** A page that had to be loaded opens by itself only while its list screen is open (in front) and the copy is here. */
    fun shelfAutoOpen(shelf: PageShelf?, pendingLabel: String?, front: Boolean): PageShelfEntry? {
        if (!front || pendingLabel == null || shelf == null) return null
        val row = shelf.pages.firstOrNull { it.label == pendingLabel } ?: return null
        if (row.gone || row.have <= 0) return null
        return row
    }

    // Settings → Pages → Your pages and the editor's share wording.

    fun ownPageStatus(gone: Boolean, shared: Boolean, texts: PageTexts): String = when {
        gone -> texts.text(PageMsg.STATUS_TAKEN_DOWN)
        shared -> texts.text(PageMsg.FOR_ALL_CONTACTS)
        else -> texts.text(PageMsg.ONLY_IN_CHATS)
    }

    fun ownPageLine(publishMs: Long, gone: Boolean, shared: Boolean, texts: PageTexts,
                    locale: Locale = Locale.getDefault(), zone: ZoneId = ZoneId.systemDefault()): String {
        val day = DateTimeFormatter.ofPattern("d MMMM", locale).withZone(zone).format(Instant.ofEpochMilli(publishMs))
        return texts.text(PageMsg.PUBLISHED_DAY, day) + " · " + ownPageStatus(gone, shared, texts)
    }

    fun deleteAllAsk(anyShared: Boolean, texts: PageTexts): String =
        texts.text(if (anyShared) PageMsg.DELETE_ALL_ASK_SHARED else PageMsg.DELETE_ALL_ASK)

    fun editorUi(fromChat: Boolean, newVersion: Boolean, shared: Boolean, texts: PageTexts): PageEditorUi = when {
        newVersion -> PageEditorUi(
            kind = PageEditorKind.NEW_VERSION,
            showShareSwitch = false,
            shareDefault = shared,
            shareLabel = null,
            note = "",
            extraNote = null,
            previewButton = texts.text(PageMsg.SAVE_NEW_VERSION),
            newVersionNote = texts.text(PageMsg.NEW_VERSION_NOTE) +
                if (shared) " " + texts.text(PageMsg.SHARED_VERSION_NOTE) else "",
        )
        fromChat -> PageEditorUi(
            kind = PageEditorKind.NEW_FROM_CHAT,
            showShareSwitch = true,
            shareDefault = false,
            shareLabel = texts.text(PageMsg.ALSO_PUBLISH),
            note = texts.text(PageMsg.SHARE_NOTE),
            extraNote = null,
            previewButton = texts.text(PageMsg.SEND),
            newVersionNote = null,
        )
        else -> PageEditorUi(
            kind = PageEditorKind.NEW_WITHOUT_CHAT,
            showShareSwitch = false,
            shareDefault = true,
            shareLabel = null,
            note = texts.text(PageMsg.SHARE_NOTE),
            extraNote = texts.text(PageMsg.NO_CHAT_NOTE),
            previewButton = texts.text(PageMsg.PUBLISH),
            newVersionNote = null,
        )
    }

    /** Local date and time words for the published list screens (E-148 V). */
    internal class PageClock(private val times: NetworkTimes, private val nowMs: Long) {
        private val dayFormat = DateTimeFormatter.ofPattern("d MMMM", times.locale).withZone(times.zone)
        private val timeFormat = DateTimeFormatter.ofPattern(if (times.is24Hour) "H:mm" else "h:mm a", times.locale).withZone(times.zone)
        private fun date(ms: Long) = Instant.ofEpochMilli(ms).atZone(times.zone).toLocalDate()
        fun day(ms: Long): String = dayFormat.format(Instant.ofEpochMilli(ms))
        fun time(ms: Long): String = timeFormat.format(Instant.ofEpochMilli(ms))
        fun dayTime(ms: Long): String = day(ms) + ", " + time(ms)
        fun topStamp(ms: Long): String = if (date(ms) == date(nowMs)) time(ms) else dayTime(ms)
    }

    /** An own page's line uses the photo words, over the internet too; a group page that reached some says how many. */
    fun pageItemToPhotoForStatus(item: PageItem): PhotoItem = PhotoItem(
        id = item.id, mine = item.mine, peerName = item.peerName,
        status = if (item.mine && item.state == "waiting" && item.sentCount in 1 until item.recipientsTotal) PhotoStatus.SENT
            else PhotoModel.statusFor(item.mine, item.state, item.reason),
        percent = item.progress, kind = "page", authorId = item.authorId,
        retryFromNode = item.retry, sentCount = item.sentCount, recipientsTotal = item.recipientsTotal,
        createdMs = item.createdMs, sentAtMs = item.sentAtMs,
        store = item.store.takeUnless { item.group && it == "stored" },
        internetOn = item.internetOn || (item.group && item.store == "stored"),
    )
}
