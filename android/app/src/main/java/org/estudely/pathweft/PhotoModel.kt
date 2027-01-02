package org.estudely.pathweft

import android.content.res.Resources
import org.json.JSONObject
import java.util.Base64
import java.util.Locale

/*
 * What the photo screens show (design sections 4, 7 and 8 P5/P6): one photo in one chat, its status line, whether
 * the photo button may be shown at all, and which system picker or save route the Android version takes. No Android
 * types beyond the resource reader, so JVM tests check every state. The node part is built by other jobs against
 * docs/items-node-contract.md; until that contract lands here, [FakePhotoNode] is the node and [PhotoNodeBridge]
 * speaks to the real node through the operation names in [PhotoNodeBridge] alone, so the contract changes one file.
 */

/** One photo's place: sending or receiving, waiting, done, or refused, in the words of section 7. */
internal enum class PhotoStatus {
    SENDING, WAITING_NEAR, SENT, NOT_SENT_NO_ROOM, NOT_SENT_EXPIRED, NOT_SENT_REFUSED,
    RECEIVING, PAUSED_OUT_OF_REACH, RECEIVED, FAILED_RECEIVE, FAILED_ASK_AGAIN, FAILED_SPACE_FULL, CANNOT_SHOW,
}

/** One recipient of an own group item (`item_recipients`): the personal words for that member. */
internal data class PhotoMember(
    val member: String, val state: String, val reason: String?, val progress: Int = 0,
    val store: String? = null, val over: String? = null,
)

/** The `item_can_send` answer (contract): which kinds this node takes, and whether this chat may send one now. */
internal data class ItemCanSend(
    val kinds: List<String>,
    val nodeOk: Boolean = true,
    val nodeReason: String? = null,
    val nearby: Boolean = false,
    val membersNearby: Int = 0,
    val group: Boolean = false,
)

internal data class PhotoItem(
    val id: String,
    val mine: Boolean,
    /** The other person's name, or the sender's name in a group; the status lines say it where the design does. */
    val peerName: String,
    val status: PhotoStatus,
    /** 0..100 while sending or receiving; ignored for the settled states. */
    val percent: Int = 0,
    val width: Int = 0,
    val height: Int = 0,
    /** Group only: one row per member, shown in the details under the photo. */
    val members: List<PhotoMember> = emptyList(),
    /** Raised when the bytes behind this id change, so a shown bitmap is decoded again. */
    val bytesVersion: Long = 0,
    /** `photo` today; `voice` is the second kind and uses the same commands and states. */
    val kind: String = "photo",
    /** The writer's node ID from the row; the screen turns it into the name it knows. */
    val authorId: String = "",
    /** The row's `retry` field: true when `item_retry` is allowed for this item. */
    val retryFromNode: Boolean = false,
    /** Own group items: how many recipients got it, of how many. */
    val sentCount: Int = 0,
    val recipientsTotal: Int = 0,
    val durationMs: Long = 0,
    /** The row's `created_ms`: when the photo stands in the chat's order (review point 1). */
    val createdMs: Long = 0,
    /** The row's `sent_at_ms`: the sender's time when Send was pressed; 0 when absent or out of limits. */
    val sentAtMs: Long = 0,
    /** The row's `thumbnail_ready`: no picture bytes may be read before it is true (point 9). */
    val thumbnailReady: Boolean = true,
    /** Stored-copy stage from the row (`waiting`, `uploading`, `stored`, `downloading`), null when nearby only. */
    val store: String? = null,
    /** How an arrived photo came (`internet`), null for nearby or when absent. */
    val over: String? = null,
    /** True when Internet is usable for photos now (state `on`); used for the waiting words. */
    val internetOn: Boolean = false,
    /** The cleaned caption sent with the photo (or empty). One item with the photo, never a text message. */
    val caption: String = "",
) {
    val key: String get() = "photo:$id"
    val clampedPercent: Int get() = percent.coerceIn(0, 100)
    /** The full photo can be opened only once it is all here (or it is ours and already sent). */
    val complete: Boolean get() = status == PhotoStatus.RECEIVED || status == PhotoStatus.SENT
}

/** The words of the photo screens, from `res/values/photos.xml`. */
internal enum class PhotoMsg {
    ADD_PHOTO, SENDING, SENDING_INTERNET, WAITS_NEAR_YOU, WAITS_NEAR_EACH_OTHER, WAITING_TO_SEND, WAITING_PHONE,
    SENT, SENT_TO_N_OF_M, NOT_SENT_NO_ROOM,
    NOT_SENT_ROOM_FULL_FOR_YOU, NOT_SENT_AFTER_7_DAYS, NOT_SENT, RECEIVING, RECEIVING_INTERNET, PAUSED_OUT_OF_REACH,
    RECEIVED, RECEIVED_INTERNET,
    FAILED_RECEIVE, FAILED_ASK_AGAIN, FAILED_SPACE_FULL, QUEUE_FULL, SPACE_FULL, CANNOT_SHOW, RETRY, PREVIEW_DETAILS,
    PREVIEW_INTERNET, PREVIEW_WAITS_OFF, PREVIEW_WAITS_NEAR, SEND, CANCEL, COULD_NOT_SAVE, COULD_NOT_DELETE,
    SAVE_TO_GALLERY, SAVED_TO_GALLERY, DELETE, DELETE_ASK_TITLE, DELETE_ASK_BODY, CLOSE, ZOOM,
    SPACE_USED, DELETE_ALL_PHOTOS, DELETE_ALL_ASK, PHOTOS_DELETED, TOO_LARGE, NOT_A_PHOTO,
    DESC_PHOTO_FROM, DESC_PHOTO_TO_SENDING, DESC_PHOTO_TO, DESC_PHOTO_RECEIVING, OPEN_PHOTO,
}

internal val PHOTO_STRINGS: Map<PhotoMsg, Int> = mapOf(
    PhotoMsg.ADD_PHOTO to R.string.photo_add,
    PhotoMsg.SENDING to R.string.photo_sending,
    PhotoMsg.SENDING_INTERNET to R.string.photo_sending_internet,
    PhotoMsg.WAITS_NEAR_YOU to R.string.photo_waits_near_you,
    PhotoMsg.WAITS_NEAR_EACH_OTHER to R.string.photo_waits_near_each_other,
    PhotoMsg.WAITING_TO_SEND to R.string.photo_waiting_to_send,
    PhotoMsg.WAITING_PHONE to R.string.photo_waiting_phone,
    PhotoMsg.SENT to R.string.photo_sent,
    PhotoMsg.SENT_TO_N_OF_M to R.string.photo_sent_to_n_of_m,
    PhotoMsg.NOT_SENT to R.string.photo_not_sent,
    PhotoMsg.FAILED_ASK_AGAIN to R.string.photo_failed_ask_again,
    PhotoMsg.FAILED_SPACE_FULL to R.string.photo_failed_space_full,
    PhotoMsg.COULD_NOT_SAVE to R.string.photo_could_not_save,
    PhotoMsg.COULD_NOT_DELETE to R.string.photo_could_not_delete,
    PhotoMsg.QUEUE_FULL to R.string.photo_queue_full,
    PhotoMsg.SPACE_FULL to R.string.photo_space_full,
    PhotoMsg.NOT_SENT_NO_ROOM to R.string.photo_not_sent_no_room,
    PhotoMsg.NOT_SENT_ROOM_FULL_FOR_YOU to R.string.photo_not_sent_room_full_for_you,
    PhotoMsg.NOT_SENT_AFTER_7_DAYS to R.string.photo_not_sent_after_7_days,
    PhotoMsg.RECEIVING to R.string.photo_receiving,
    PhotoMsg.RECEIVING_INTERNET to R.string.photo_receiving_internet,
    PhotoMsg.PAUSED_OUT_OF_REACH to R.string.photo_paused_out_of_reach,
    PhotoMsg.RECEIVED to R.string.photo_received,
    PhotoMsg.RECEIVED_INTERNET to R.string.photo_received_internet,
    PhotoMsg.FAILED_RECEIVE to R.string.photo_failed_receive,
    PhotoMsg.CANNOT_SHOW to R.string.photo_cannot_show,
    PhotoMsg.RETRY to R.string.photo_retry,
    PhotoMsg.PREVIEW_DETAILS to R.string.photo_preview_details,
    PhotoMsg.PREVIEW_INTERNET to R.string.photo_preview_internet,
    PhotoMsg.PREVIEW_WAITS_OFF to R.string.photo_preview_waits_off,
    PhotoMsg.PREVIEW_WAITS_NEAR to R.string.photo_preview_waits_near,
    PhotoMsg.SEND to R.string.photo_send,
    PhotoMsg.CANCEL to R.string.photo_cancel,
    PhotoMsg.SAVE_TO_GALLERY to R.string.photo_save_to_gallery,
    PhotoMsg.SAVED_TO_GALLERY to R.string.photo_saved_to_gallery,
    PhotoMsg.DELETE to R.string.photo_delete,
    PhotoMsg.DELETE_ASK_TITLE to R.string.photo_delete_ask_title,
    PhotoMsg.DELETE_ASK_BODY to R.string.photo_delete_ask_body,
    PhotoMsg.CLOSE to R.string.photo_close,
    PhotoMsg.SPACE_USED to R.string.photo_space_used,
    PhotoMsg.DELETE_ALL_PHOTOS to R.string.photo_delete_all,
    PhotoMsg.DELETE_ALL_ASK to R.string.photo_delete_all_ask,
    PhotoMsg.PHOTOS_DELETED to R.string.photo_deleted_all,
    PhotoMsg.TOO_LARGE to R.string.photo_too_large,
    PhotoMsg.NOT_A_PHOTO to R.string.photo_not_a_photo,
    PhotoMsg.DESC_PHOTO_FROM to R.string.photo_desc_from,
    PhotoMsg.DESC_PHOTO_TO_SENDING to R.string.photo_desc_to_sending,
    PhotoMsg.DESC_PHOTO_TO to R.string.photo_desc_to,
    PhotoMsg.DESC_PHOTO_RECEIVING to R.string.photo_desc_receiving,
    PhotoMsg.OPEN_PHOTO to R.string.photo_open,
    PhotoMsg.ZOOM to R.string.photo_zoom,
)

/** The resource names that do not follow "photo_" plus the lower-case entry name (see ChatModel.chatTextName). */
internal val PHOTO_SHARED_TEXTS: Map<PhotoMsg, String> = mapOf(
    PhotoMsg.ADD_PHOTO to "photo_add",
    PhotoMsg.DESC_PHOTO_FROM to "photo_desc_from",
    PhotoMsg.DESC_PHOTO_TO_SENDING to "photo_desc_to_sending",
    PhotoMsg.DESC_PHOTO_TO to "photo_desc_to",
    PhotoMsg.DESC_PHOTO_RECEIVING to "photo_desc_receiving",
    PhotoMsg.DELETE_ALL_PHOTOS to "photo_delete_all",
    PhotoMsg.PHOTOS_DELETED to "photo_deleted_all",
    PhotoMsg.OPEN_PHOTO to "photo_open",
)

internal fun photoTextName(id: PhotoMsg): String = PHOTO_SHARED_TEXTS[id] ?: ("photo_" + id.name.lowercase())

internal interface PhotoTexts {
    fun text(id: PhotoMsg, vararg args: Any): String
}

internal class ResourcePhotoTexts(private val resources: Resources) : PhotoTexts {
    override fun text(id: PhotoMsg, vararg args: Any): String =
        resources.getString(PHOTO_STRINGS.getValue(id), *args)
}

internal object PhotoModel {
    /** Longest caption in Unicode characters (scalar values), matching the core's MAX_CAPTION_CHARS. */
    const val MAX_CAPTION_CHARS = 500
    /** Chat-list and notification preview of a caption: one line, at most this many characters. */
    const val PREVIEW_CAPTION_CHARS = 120

    /** Clean a caption like message text (control and direction characters removed, lines kept). */
    fun cleanCaption(raw: String?, max: Int = MAX_CAPTION_CHARS, keepLines: Boolean = true): String =
        FeedText.clean(raw.orEmpty(), max, keepLines)

    /** One-line caption for a chat list or a notification (line breaks and runs of spaces become one space). */
    fun captionPreview(raw: String?, max: Int = PREVIEW_CAPTION_CHARS): String =
        FeedText.clean(raw.orEmpty(), max, keepLines = false).replace(Regex(" +"), " ")

    /** The photo/voice word with the caption after it, marked as a photo: "Photo: <caption>". */
    fun markedCaption(word: String, caption: String?): String {
        val clean = captionPreview(caption)
        return if (clean.isEmpty()) word else "$word: $clean"
    }

    /** The caption alone for Copy, or null when there is none. */
    fun copyCaption(item: PhotoItem): String? {
        if (item.kind == "voice") return null
        return cleanCaption(item.caption).takeIf { it.isNotBlank() }
    }

    /**
     * Names the photos for the chat shown now: own photos the chat's name, incoming ones the sender's saved name.
     * The names can finish loading after the photo list did, so this runs again on every render.
     */
    fun namedPhotos(photos: List<PhotoItem>, ownName: String?, names: Map<String, String>): List<PhotoItem> =
        photos.map { item ->
            when {
                item.mine -> if (ownName != null) item.copy(peerName = ownName) else item
                item.authorId.isNotEmpty() ->
                    item.copy(peerName = ChatModel.name(item.authorId, names[item.authorId]))
                else -> item
            }
        }

    /** Group photo member lines: the saved name, else the same short ID the chat title uses. */
    fun namedMembers(members: List<PhotoMember>, names: Map<String, String>): List<PhotoMember> =
        members.map { it.copy(member = ChatModel.name(it.member, names[it.member])) }

    /**
     * The status line under the photo (section 7). For a group photo the sender's own bubble says the short words;
     * [PhotoItem.memberLines] carry each member's line for the details.
     */
    fun statusLine(item: PhotoItem, texts: PhotoTexts): String = when (item.status) {
        PhotoStatus.SENDING ->
            if (photoGoesOverInternet(item) && item.store == "uploading") texts.text(PhotoMsg.SENDING_INTERNET)
            else texts.text(PhotoMsg.SENDING, item.clampedPercent)
        PhotoStatus.WAITING_NEAR -> when {
            photoGoesOverInternet(item) && item.store == "stored" -> texts.text(PhotoMsg.WAITING_PHONE, item.peerName)
            photoGoesOverInternet(item) && item.store == "uploading" -> texts.text(PhotoMsg.SENDING_INTERNET)
            photoGoesOverInternet(item) -> texts.text(PhotoMsg.WAITING_TO_SEND)
            else -> texts.text(PhotoMsg.WAITS_NEAR_EACH_OTHER)
        }
        PhotoStatus.SENT -> if (item.recipientsTotal > 0 && item.sentCount in 0 until item.recipientsTotal)
            texts.text(PhotoMsg.SENT_TO_N_OF_M, item.sentCount, item.recipientsTotal) else texts.text(PhotoMsg.SENT)
        PhotoStatus.NOT_SENT_NO_ROOM -> texts.text(PhotoMsg.NOT_SENT_NO_ROOM, item.peerName)
        PhotoStatus.NOT_SENT_EXPIRED -> texts.text(PhotoMsg.NOT_SENT_AFTER_7_DAYS)
        PhotoStatus.NOT_SENT_REFUSED -> texts.text(PhotoMsg.NOT_SENT)
        PhotoStatus.RECEIVING ->
            if (item.kind == "photo" && item.store in setOf("waiting", "downloading"))
                texts.text(PhotoMsg.RECEIVING_INTERNET)
            else texts.text(PhotoMsg.RECEIVING, item.clampedPercent)
        PhotoStatus.PAUSED_OUT_OF_REACH ->
            if (item.kind == "photo" && item.store in setOf("waiting", "downloading"))
                texts.text(PhotoMsg.RECEIVING_INTERNET)
            else texts.text(PhotoMsg.PAUSED_OUT_OF_REACH, item.peerName)
        PhotoStatus.RECEIVED ->
            if (item.kind == "photo" && item.over == "internet") texts.text(PhotoMsg.RECEIVED_INTERNET)
            else texts.text(PhotoMsg.RECEIVED)
        PhotoStatus.FAILED_RECEIVE -> texts.text(PhotoMsg.FAILED_RECEIVE)
        PhotoStatus.FAILED_ASK_AGAIN -> texts.text(PhotoMsg.FAILED_ASK_AGAIN, item.peerName)
        PhotoStatus.FAILED_SPACE_FULL -> texts.text(PhotoMsg.FAILED_SPACE_FULL, item.peerName)
        PhotoStatus.CANNOT_SHOW -> texts.text(PhotoMsg.CANNOT_SHOW)
    }

    /**
     * The line under a photo as its bubble shows it: the status words with the sending time before them, in the
     * words and limits of a text bubble (the sender's time, plus "arrived" when it came 5 minutes or later).
     */
    fun bubbleLine(item: PhotoItem, texts: PhotoTexts, times: ChatTimes, nowMs: Long, chatTexts: ChatTexts): String {
        val status = statusLine(item, texts)
        val sent = item.sentAtMs.takeIf { it > 0 }
        val shownAt = sent ?: item.createdMs
        val time = if (shownAt > 0) chatShortTime(shownAt, times, nowMs, chatTexts) else ""
        val arrived = if (sent != null && item.createdMs - sent >= 300_000L)
            chatTexts.text(ChatMsg.SENT_ARRIVED, time, chatArrivalTime(item.createdMs, sent, times, nowMs, chatTexts))
            else time
        return when {
            arrived.isEmpty() -> upperFirst(status)
            status.isEmpty() -> arrived
            else -> chatTexts.text(ChatMsg.TIME_AND_STATUS, arrived, status)
        }
    }

    /** A status standing on a line of its own keeps its capital; after a comma the resource's small first letter stays. */
    private fun upperFirst(text: String): String = text.replaceFirstChar { it.uppercase(Locale.ENGLISH) }

    /** One recipient's line in a group photo's details, with the personal words for that member. */
    fun memberLine(member: PhotoMember, texts: PhotoTexts, internetOn: Boolean = false, kind: String = "photo"): String {
        val name = member.member
        val memberInternet = kind == "photo" && (internetOn || member.store != null)
        val line = when (member.state) {
            "sending" ->
                if (memberInternet && member.store == "uploading") "$name: ${texts.text(PhotoMsg.SENDING_INTERNET)}"
                else "$name: ${texts.text(PhotoMsg.SENDING, member.progress.coerceIn(0, 100))}"
            "waiting" -> when {
                memberInternet && member.store == "stored" -> "$name: ${texts.text(PhotoMsg.WAITING_PHONE, name)}"
                memberInternet && member.store == "uploading" -> "$name: ${texts.text(PhotoMsg.SENDING_INTERNET)}"
                memberInternet -> "$name: ${texts.text(PhotoMsg.WAITING_TO_SEND)}"
                else -> "$name: ${texts.text(PhotoMsg.WAITS_NEAR_EACH_OTHER)}"
            }
            "sent", "received" -> "$name: ${texts.text(PhotoMsg.SENT)}"
            "failed" -> when (member.reason) {
                "no_room" -> "$name: ${texts.text(PhotoMsg.NOT_SENT_NO_ROOM, name)}"
                "expired" -> "$name: ${texts.text(PhotoMsg.NOT_SENT_AFTER_7_DAYS)}"
                else -> "$name: ${texts.text(PhotoMsg.NOT_SENT)}"
            }
            else -> name
        }
        return line
    }

    /** The contract's row table: (own, state, reason) to our status. Pure, so every row is tested. */
    fun statusFor(own: Boolean, state: String, reason: String?): PhotoStatus = when {
        own && state == "waiting" -> PhotoStatus.WAITING_NEAR
        own && state == "sending" -> PhotoStatus.SENDING
        own && state == "sent" -> PhotoStatus.SENT
        own && state == "failed" && reason == "no_room" -> PhotoStatus.NOT_SENT_NO_ROOM
        own && state == "failed" && reason == "expired" -> PhotoStatus.NOT_SENT_EXPIRED
        own && state == "failed" -> PhotoStatus.NOT_SENT_REFUSED
        !own && state == "receiving" -> PhotoStatus.RECEIVING
        !own && state == "paused" -> PhotoStatus.PAUSED_OUT_OF_REACH
        !own && state == "received" -> PhotoStatus.RECEIVED
        !own && state == "failed" && reason == "gave_up" -> PhotoStatus.FAILED_ASK_AGAIN
        !own && state == "failed" && reason == "expired" -> PhotoStatus.FAILED_ASK_AGAIN
        !own && state == "failed" && reason == "space_full" -> PhotoStatus.FAILED_SPACE_FULL
        !own && state == "failed" -> PhotoStatus.FAILED_RECEIVE
        own -> PhotoStatus.WAITING_NEAR
        else -> PhotoStatus.FAILED_RECEIVE
    }

    /** Which operation failed, for [failureText]: a send says "Not sent", a save or delete says so plainly. */
    enum class Failure { SEND, SAVE, DELETE }

    /** Every contract error (docs/items-node-contract.md, Errors) mapped to plain words; never the raw error. */
    fun failureText(error: String?, failure: Failure, texts: PhotoTexts): String = when (failure) {
        Failure.SAVE -> texts.text(PhotoMsg.COULD_NOT_SAVE)
        Failure.DELETE -> texts.text(PhotoMsg.COULD_NOT_DELETE)
        Failure.SEND -> when {
            error == null -> upperFirst(texts.text(PhotoMsg.NOT_SENT))
            error.startsWith("item_queue_full") -> texts.text(PhotoMsg.QUEUE_FULL)
            error.startsWith("item_space_full") -> texts.text(PhotoMsg.SPACE_FULL)
            error.startsWith("item_too_large") -> texts.text(PhotoMsg.TOO_LARGE)
            else -> upperFirst(texts.text(PhotoMsg.NOT_SENT))
        }
    }

    /** Send failures, the common call: [failureText] with [Failure.SEND]. */
    fun errorText(error: String?, texts: PhotoTexts): String = failureText(error, Failure.SEND, texts)

    /** Retry is offered only when the node's row says `retry` is true (review point 12). */
    fun canRetry(item: PhotoItem): Boolean = item.mine && item.retryFromNode

    /** What TalkBack reads for the bubble: "Photo from Ali, received", "Photo to Ali, sending, 40 percent". */
    fun talkBackDescription(item: PhotoItem, texts: PhotoTexts): String = when {
        !item.mine && item.status == PhotoStatus.RECEIVED -> texts.text(PhotoMsg.DESC_PHOTO_FROM, item.peerName)
        !item.mine && item.status == PhotoStatus.RECEIVING -> texts.text(PhotoMsg.DESC_PHOTO_RECEIVING, item.peerName, item.clampedPercent)
        item.mine && item.status == PhotoStatus.SENDING -> texts.text(PhotoMsg.DESC_PHOTO_TO_SENDING, item.peerName, item.clampedPercent)
        item.mine -> texts.text(PhotoMsg.DESC_PHOTO_TO, item.peerName)
        else -> texts.text(PhotoMsg.DESC_PHOTO_FROM, item.peerName)
    }

    /**
     * Progress is announced at most every 25 % (section 7): the step to announce for [percent] after [lastAnnounced],
     * or null when this change is not a new step. Pure, so the throttling is tested without a screen.
     */
    /**
     * Per-item announcement steps (point 12): a recycled row must not carry one photo's step to the next.
     * Bounded: the eldest item is forgotten once more than [MAX] are tracked.
     */
    fun announceStep(percent: Int, lastAnnounced: Int): Int? {
        val step = (percent.coerceIn(0, 100) / 25) * 25
        return step.takeIf { it != lastAnnounced }
    }

    /** "About 180 KB. Location and other details are removed." */
    fun previewDetails(bytes: Int, texts: PhotoTexts): String =
        texts.text(PhotoMsg.PREVIEW_DETAILS, sizeWords(bytes))

    /** How photos can travel right now, for the page before sending. */
    enum class PhotoNet { ONLINE, OFF, WAITING }

    /** The photo preview's Internet case: on and usable, off, or on but not usable now (roaming, no network). */
    fun netMode(model: InternetModel): PhotoNet = when {
        model.state == "on" -> PhotoNet.ONLINE
        !model.enabled || model.state in setOf("off", "stopped", "needs_enrollment") -> PhotoNet.OFF
        else -> PhotoNet.WAITING
    }

    /** True when this photo or page (not a voice message) can use the internet at all right now. */
    private fun photoGoesOverInternet(item: PhotoItem): Boolean =
        item.kind in setOf("photo", "page") && (item.internetOn || item.store != null)

    /**
     * The line before sending with no nearby route: goes over the internet, waits with Internet off, or
     * waits nearby while Internet is on but not usable (roaming or no network).
     */
    fun previewWaitsNear(peerName: String, texts: PhotoTexts, net: PhotoNet = PhotoNet.WAITING): String =
        when (net) {
            PhotoNet.ONLINE -> texts.text(PhotoMsg.PREVIEW_INTERNET, peerName)
            PhotoNet.OFF -> texts.text(PhotoMsg.PREVIEW_WAITS_OFF, peerName)
            PhotoNet.WAITING -> texts.text(PhotoMsg.PREVIEW_WAITS_NEAR, peerName)
        }

    /** One item row from the node (`item_list`), including the stored-copy fields. Pure, so JVM tests parse rows. */
    fun parseRow(row: JSONObject, peerId: String, internetOn: Boolean = false): PhotoItem {
        val own = row.optBoolean("own", false)
        val author = row.optString("author")
        val store = row.optString("store").takeIf { it in setOf("waiting", "uploading", "stored", "downloading") }
        val over = row.optString("over").takeIf { it == "internet" }
        return PhotoItem(
            id = row.optString("id"),
            mine = own,
            peerName = if (own) peerId else author,
            status = statusFor(own, row.optString("state"), row.optString("reason").takeIf { it.isNotEmpty() }),
            percent = row.optInt("progress", 0),
            width = row.optInt("width", 0),
            height = row.optInt("height", 0),
            durationMs = row.optLong("duration_ms", 0),
            bytesVersion = row.optLong("size", 0) * 31 + row.optLong("thumbnail_size", 0),
            kind = row.optString("kind").ifEmpty { "photo" },
            authorId = author,
            retryFromNode = row.optBoolean("retry", false),
            sentCount = row.optInt("recipients_sent", 0),
            recipientsTotal = row.optInt("recipients_total", 0),
            createdMs = row.optLong("created_ms", 0),
            sentAtMs = row.optLong("sent_at_ms", 0),
            thumbnailReady = row.optBoolean("thumbnail_ready", false),
            store = store,
            over = over,
            internetOn = internetOn,
            caption = cleanCaption(row.optString("caption")),
        )
    }

    /** Settings: "Photos use 3.2 MB on this phone" style words; 0 is "No photos" through the same resource. */
    fun spaceText(bytes: Long, texts: PhotoTexts): String =
        texts.text(PhotoMsg.SPACE_USED, sizeWords(bytes.coerceAtLeast(0)))

    fun sizeWords(bytes: Long): String = when {
        bytes < 1024 -> "$bytes B"
        bytes < 1024 * 1024 -> {
            val kb = (bytes + 512) / 1024
            "$kb KB"
        }
        else -> String.format(Locale.ENGLISH, "%.1f MB", bytes.toDouble() / (1024.0 * 1024.0))
    }

    fun sizeWords(bytes: Int): String = sizeWords(bytes.toLong())

    /**
     * The photo button stays hidden while the node does not offer this kind, or the command is unknown, so this
     * branch can merge early without anyone seeing it (task point 4; contract `item_can_send`).
     */
    fun photoButtonVisible(canSend: ItemCanSend?, kind: String = "photo"): Boolean =
        canSend != null && kind in canSend.kinds && canSend.nodeOk

    // The picker and Save routes by Android version (section 7). Pure: the caller passes what Build reports.

    enum class PickRoute { MEDIA_PICKER, OPEN_DOCUMENT }

    /**
     * API 33+ always has the media picker; API 30–32 only with SDK extension 2; below that, a document to open.
     * None of them needs a storage permission.
     */
    fun pickRoute(sdkInt: Int, sdkExtension: Int): PickRoute = when {
        sdkInt >= 33 -> PickRoute.MEDIA_PICKER
        sdkInt >= 30 && sdkExtension >= 2 -> PickRoute.MEDIA_PICKER
        else -> PickRoute.OPEN_DOCUMENT
    }

    enum class SaveRoute { MEDIA_STORE, CREATE_DOCUMENT }

    /** API 29+ writes to `Pictures/Pathweft` with no permission; 26–28 asks where through a create-document intent. */
    fun saveRoute(sdkInt: Int): SaveRoute =
        if (sdkInt >= 29) SaveRoute.MEDIA_STORE else SaveRoute.CREATE_DOCUMENT

    fun failureText(failure: PhotoPrepFailure, texts: PhotoTexts): String = when (failure) {
        PhotoPrepFailure.TOO_LARGE -> texts.text(PhotoMsg.TOO_LARGE)
        PhotoPrepFailure.NOT_A_PHOTO -> texts.text(PhotoMsg.NOT_A_PHOTO)
        PhotoPrepFailure.BAD_METADATA_SURVIVED -> texts.text(PhotoMsg.NOT_A_PHOTO)
    }
}

/**
 * Whether a refused answer means this node build has no item commands at all (review point 4): the serde
 * unknown-variant/unknown-field refusal an older node gives a command it does not know. Any other failure
 * (stopped, busy, timed out) must not turn photos off for good.
 */
internal fun isUnknownItemCommand(error: String?): Boolean =
    error != null && ("unknown variant" in error || "unknown field" in error)

/** Growing pause between support probes after a failure that was not a refusal (point 4): 5 s doubling to 60 s. */
internal class ProbeBackoff {
    private var failures = 0
    @Synchronized fun delayMs(): Long {
        failures++
        return minOf(MAX_MS, BASE_MS shl (failures - 1).coerceAtMost(4))
    }
    @Synchronized fun reset() { failures = 0 }
    companion object {
        const val BASE_MS = 5_000L
        const val MAX_MS = 60_000L
    }
}

/** Tracks the last announced progress step per photo id; see [PhotoModel.announceStep]. */
internal class PhotoAnnouncer(private val maxItems: Int = 32) {
    private val last = object : LinkedHashMap<String, Int>(16, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, Int>): Boolean = size > maxItems
    }

    /** The new step to announce for [itemId] at [percent], or null when it is not a new step. */
    @Synchronized fun step(itemId: String, percent: Int): Int? {
        val announced = PhotoModel.announceStep(percent, last[itemId] ?: -1) ?: return null
        last[itemId] = announced
        return announced
    }

    @Synchronized fun forget(itemId: String) {
        last.remove(itemId)
    }
}

/**
 * The small node interface the Android photo screens work against. The real node (other jobs, against
 * docs/items-node-contract.md) implements it in [PhotoNodeBridge]; screens and tests use [FakePhotoNode] until the
 * contract is in hand. Bytes travel base64 only inside the bridge call, never in a log.
 */
internal interface PhotoNode {
    /**
     * Whether this node build speaks items at all, probed with at most one call per node start (point 2):
     * false means the app behaves exactly as 0.3.24 (no button, no Settings rows, no further calls). The fake
     * answers from [FakePhotoNode.photosEnabled] without a call.
     */
    fun supported(): Boolean = true

    /** The `item_can_send` answer for this chat and kind; null when the command is unknown (button hidden). */
    fun canSend(peerId: String, group: Boolean, kind: String = "photo"): ItemCanSend?

    /** A nearby route to the peer exists right now (photos go only nearby). */
    fun nearbyNow(peerId: String, group: Boolean): Boolean

    /** Queue one item for [peerId] (or every member of the group); returns the new item id. */
    fun sendPhoto(
        peerId: String, group: Boolean, kind: String, thumbnail: ByteArray, data: ByteArray,
        width: Int = 0, height: Int = 0, durationMs: Long = 0, caption: String? = null,
    ): String?

    /** The contract error of the last failed call, for [PhotoModel.errorText]; never shown raw. */
    fun lastError(): String? = null

    /**
     * One page of a chat's items: [start]/[limit] as the node counts them (newest first there), returned here
     * oldest first. Null when the list could not be read (point 3): the caller keeps what it already shows.
     * [totalPhotos] says how many the node holds in all, for loading older pages (point 12).
     */
    fun listPhotos(peerId: String, group: Boolean, start: Int = 0, limit: Int = 100): List<PhotoItem>?

    /**
     * One `item_list` batch with the count of RAW rows it held: photos are only the rows this screen keeps,
     * while [rawRows] also counts pages and voice notes so the next `start` is right. The default wraps
     * [listPhotos] for simple fakes that hold one kind only.
     */
    fun photoBatch(peerId: String, group: Boolean, start: Int = 0, limit: Int = 100): ChatItemBatch<PhotoItem>? {
        val items = listPhotos(peerId, group, start, limit) ?: return null
        return ChatItemBatch(items, items.size, totalPhotos(peerId, group))
    }

    /** How many items the chat holds in all, from the last `item_list` paging; -1 until one was read. */
    fun totalPhotos(peerId: String, group: Boolean): Int = -1

    /** One recipient row per member of an own group item; empty when there is nothing to show. */
    fun recipients(itemId: String): List<PhotoMember> = emptyList()

    /** Thumbnail bytes while incomplete, the full bytes once complete; null when there is nothing to show. */
    fun readPhotoBytes(itemId: String, thumbnail: Boolean): ByteArray?

    fun deletePhoto(itemId: String): Boolean

    fun deleteAllPhotos(): Boolean

    /** Bytes of received photos on this phone, for Settings (`item_space`'s `used`). */
    fun photoSpaceBytes(): Long

    /** Ask again after a failed or expired send. */
    fun retryPhoto(itemId: String): Boolean

    /** The node-wide revision; null when the node does not know it (always refresh then). */
    fun revision(): Long? = null
}

/**
 * An in-memory fake built to docs/items-node-contract.md, for JVM tests and the on-screen preview. With
 * [photosEnabled] off (the default) `item_can_send` has no `photo` in `kinds`, so the button stays hidden exactly
 * as it would against a node without photo support. Its revision rises on every change, like the real node's.
 */
internal class FakePhotoNode(var photosEnabled: Boolean = false, var nearby: Boolean = false) : PhotoNode {
    private data class Stored(val item: PhotoItem, val thumbnail: ByteArray, val data: ByteArray)

    private val items = mutableListOf<Stored>()
    private val sentThumbs = mutableListOf<ByteArray>()
    private val sentData = mutableListOf<ByteArray>()
    private var nextId = 0
    private var revisionValue = 0L
    private val totals = mutableMapOf<String, Int>()

    /** What was handed to `sendPhoto`, for tests. */
    val sentBytes: List<ByteArray> get() = sentData
    val sentThumbnails: List<ByteArray> get() = sentThumbs

    override fun canSend(peerId: String, group: Boolean, kind: String): ItemCanSend? {
        if (!photosEnabled) return ItemCanSend(kinds = emptyList(), group = group)
        return ItemCanSend(
            kinds = listOf("photo"), group = group,
            nearby = nearby, membersNearby = if (nearby && group) 1 else 0,
        )
    }

    override fun nearbyNow(peerId: String, group: Boolean): Boolean = nearby

    override fun sendPhoto(
        peerId: String, group: Boolean, kind: String, thumbnail: ByteArray, data: ByteArray,
        width: Int, height: Int, durationMs: Long, caption: String?,
    ): String? {
        if (!photosEnabled || kind != "photo") return null
        if (data.size !in 1..PhotoLimits.MAX_PHOTO_BYTES || thumbnail.size !in 1..PhotoLimits.THUMB_MAX_BYTES) return null
        val id = "fake-${++nextId}"
        val now = System.currentTimeMillis()
        val item = PhotoItem(id, mine = true, peerName = peerId, status = PhotoStatus.SENDING,
            percent = 0, width = width, height = height, bytesVersion = 1, kind = kind,
            createdMs = now, sentAtMs = now, caption = PhotoModel.cleanCaption(caption))
        items += Stored(item, thumbnail.copyOf(), data.copyOf())
        sentThumbs += thumbnail.copyOf()
        sentData += data.copyOf()
        revisionValue++
        return id
    }

    override fun supported(): Boolean = photosEnabled || items.isNotEmpty()

    override fun listPhotos(peerId: String, group: Boolean, start: Int, limit: Int): List<PhotoItem> {
        val mine = items.filter { it.item.peerName == peerId || it.item.authorId == peerId }.map { it.item }
        totals[peerId] = mine.size
        // The node lists newest first; this fake's caller sees the page in reading order like the bridge.
        return mine.asReversed().drop(start).take(limit).asReversed()
    }

    override fun totalPhotos(peerId: String, group: Boolean): Int = totals[peerId] ?: -1

    override fun recipients(itemId: String): List<PhotoMember> =
        items.firstOrNull { it.item.id == itemId }?.item?.members.orEmpty()

    /** Test and preview helper: put a ready-made row (with its bytes) into the fake store. */
    fun add(item: PhotoItem, bytes: ByteArray, thumbnailBytes: ByteArray = bytes) {
        items += Stored(item, thumbnailBytes.copyOf(), bytes.copyOf())
        revisionValue++
    }

    override fun readPhotoBytes(itemId: String, thumbnail: Boolean): ByteArray? {
        val stored = items.firstOrNull { it.item.id == itemId } ?: return null
        return (if (thumbnail) stored.thumbnail else stored.data).copyOf()
    }

    override fun deletePhoto(itemId: String): Boolean {
        val removed = items.removeAll { it.item.id == itemId }
        if (removed) revisionValue++
        return removed
    }

    override fun deleteAllPhotos(): Boolean {
        items.clear()
        revisionValue++
        return true
    }

    override fun photoSpaceBytes(): Long =
        items.sumOf { it.data.size.toLong() + it.thumbnail.size.toLong() }

    override fun retryPhoto(itemId: String): Boolean =
        items.firstOrNull { it.item.id == itemId } != null

    override fun revision(): Long = revisionValue

    fun b64(bytes: ByteArray): String = Base64.getEncoder().encodeToString(bytes)
}
