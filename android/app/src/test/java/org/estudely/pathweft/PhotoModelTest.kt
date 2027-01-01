package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.json.JSONObject
import org.junit.Test
import org.w3c.dom.Element
import java.io.File
import java.time.Instant
import java.time.ZoneId
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

/** The photo texts really are the resource words in res/values/photos.xml. */
internal object PhotoXmlTexts : PhotoTexts {
    val strings = HashMap<String, String>()

    init {
        val root = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/res/values/photos.xml")).documentElement
        for (index in 0 until root.childNodes.length) {
            val node = root.childNodes.item(index) as? Element ?: continue
            if (node.tagName == "string") strings[node.getAttribute("name")] = node.textContent.trim()
        }
    }

    fun has(name: String) = name in strings

    override fun text(id: PhotoMsg, vararg args: Any): String =
        String.format(Locale.ENGLISH, strings.getValue(photoTextName(id)), *args)
}

class PhotoModelTest {
    private val texts = PhotoXmlTexts
    /** The real format string from photos.xml, as Android would hand it to getString after trimming. */
    private val youFormat = { word: String ->
        String.format(Locale.ENGLISH, PhotoXmlTexts.strings.getValue("photo_you"), word)
    }

    private fun item(
        status: PhotoStatus, mine: Boolean = true, percent: Int = 0, peer: String = "Ali",
        sentCount: Int = 0, recipientsTotal: Int = 0, retry: Boolean = false, kind: String = "photo",
        store: String? = null, over: String? = null, internetOn: Boolean = false,
    ) = PhotoItem(
        "id1", mine, peer, status, percent, 800, 600, kind = kind, retryFromNode = retry,
        sentCount = sentCount, recipientsTotal = recipientsTotal,
        store = store, over = over, internetOn = internetOn,
    )

    @Test fun everyContractRowMapsToItsStatus() {
        // Own rows.
        assertEquals(PhotoStatus.WAITING_NEAR, PhotoModel.statusFor(true, "waiting", null))
        assertEquals(PhotoStatus.SENDING, PhotoModel.statusFor(true, "sending", null))
        assertEquals(PhotoStatus.SENT, PhotoModel.statusFor(true, "sent", null))
        assertEquals(PhotoStatus.NOT_SENT_NO_ROOM, PhotoModel.statusFor(true, "failed", "no_room"))
        assertEquals(PhotoStatus.NOT_SENT_EXPIRED, PhotoModel.statusFor(true, "failed", "expired"))
        assertEquals(PhotoStatus.NOT_SENT_REFUSED, PhotoModel.statusFor(true, "failed", "refused"))
        assertEquals(PhotoStatus.NOT_SENT_REFUSED, PhotoModel.statusFor(true, "failed", null))
        // Incoming rows.
        assertEquals(PhotoStatus.RECEIVING, PhotoModel.statusFor(false, "receiving", null))
        assertEquals(PhotoStatus.PAUSED_OUT_OF_REACH, PhotoModel.statusFor(false, "paused", null))
        assertEquals(PhotoStatus.RECEIVED, PhotoModel.statusFor(false, "received", null))
        assertEquals(PhotoStatus.FAILED_RECEIVE, PhotoModel.statusFor(false, "failed", "broken"))
        assertEquals(PhotoStatus.FAILED_ASK_AGAIN, PhotoModel.statusFor(false, "failed", "gave_up"))
        assertEquals(PhotoStatus.FAILED_ASK_AGAIN, PhotoModel.statusFor(false, "failed", "expired"))
        assertEquals(PhotoStatus.FAILED_SPACE_FULL, PhotoModel.statusFor(false, "failed", "space_full"))
    }

    @Test fun everyStatusLineSaysTheContractWords() {
        assertEquals("sending 40%", PhotoModel.statusLine(item(PhotoStatus.SENDING, percent = 40), texts))
        assertEquals("waits until you are near each other", PhotoModel.statusLine(item(PhotoStatus.WAITING_NEAR), texts))
        assertEquals("delivered", PhotoModel.statusLine(item(PhotoStatus.SENT), texts))
        assertEquals("delivered to 3 of 5", PhotoModel.statusLine(item(PhotoStatus.SENT, sentCount = 3, recipientsTotal = 5), texts))
        assertEquals("delivered", PhotoModel.statusLine(item(PhotoStatus.SENT, sentCount = 5, recipientsTotal = 5), texts))
        assertEquals("not sent: no room on Ali’s phone", PhotoModel.statusLine(item(PhotoStatus.NOT_SENT_NO_ROOM), texts))
        assertEquals("not sent after 7 days", PhotoModel.statusLine(item(PhotoStatus.NOT_SENT_EXPIRED), texts))
        assertEquals("not sent", PhotoModel.statusLine(item(PhotoStatus.NOT_SENT_REFUSED), texts))
        assertEquals("receiving 30%", PhotoModel.statusLine(item(PhotoStatus.RECEIVING, mine = false, percent = 30), texts))
        assertEquals("paused: Ali is out of reach", PhotoModel.statusLine(item(PhotoStatus.PAUSED_OUT_OF_REACH, mine = false), texts))
        assertEquals("received", PhotoModel.statusLine(item(PhotoStatus.RECEIVED, mine = false), texts))
        assertEquals("photo could not be received", PhotoModel.statusLine(item(PhotoStatus.FAILED_RECEIVE, mine = false), texts))
        assertEquals(
            "photo could not be received. Ask Ali to send it again.",
            PhotoModel.statusLine(item(PhotoStatus.FAILED_ASK_AGAIN, mine = false), texts),
        )
        assertEquals(
            "a photo from Ali was not taken: photo space full. Delete photos in Settings.",
            PhotoModel.statusLine(item(PhotoStatus.FAILED_SPACE_FULL, mine = false), texts),
        )
        assertEquals("Photo cannot be shown.", PhotoModel.statusLine(item(PhotoStatus.CANNOT_SHOW, mine = false), texts))
    }

    @Test fun bubbleLineShowsSentTimeAndArrivedLikeTexts() {
        val times = ChatTimes(ZoneId.of("UTC"), Locale.ENGLISH, true)
        val now = Instant.parse("2026-12-30T12:00:00Z").toEpochMilli()
        val ten = Instant.parse("2026-12-30T10:00:00Z").toEpochMilli()
        fun timed(status: PhotoStatus, mine: Boolean, sent: Long, created: Long) =
            item(status, mine = mine).copy(sentAtMs = sent, createdMs = created)
        assertEquals("10:00, delivered",
            PhotoModel.bubbleLine(timed(PhotoStatus.SENT, true, ten, ten), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, received",
            PhotoModel.bubbleLine(timed(PhotoStatus.RECEIVED, false, ten, ten), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, arrived 10:05, received",
            PhotoModel.bubbleLine(timed(PhotoStatus.RECEIVED, false, ten, ten + 300_000L), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, received",
            PhotoModel.bubbleLine(timed(PhotoStatus.RECEIVED, false, ten, ten + 299_999L), texts, times, now, ChatXmlTexts))
        // A hidden or absent sending time falls back to the arrival time, as for a text.
        assertEquals("10:05, received",
            PhotoModel.bubbleLine(timed(PhotoStatus.RECEIVED, false, 0, ten + 300_000L), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, delivered",
            PhotoModel.bubbleLine(timed(PhotoStatus.SENT, true, ten, ten).copy(sentAtMs = 0), texts, times, now, ChatXmlTexts))
        // The other states read naturally after a comma: one small first letter, like the texts' state words.
        assertEquals("10:00, delivered to 3 of 5",
            PhotoModel.bubbleLine(timed(PhotoStatus.SENT, true, ten, ten).copy(sentCount = 3, recipientsTotal = 5),
                texts, times, now, ChatXmlTexts))
        assertEquals("10:00, sending 40%",
            PhotoModel.bubbleLine(timed(PhotoStatus.SENDING, true, ten, ten).copy(percent = 40),
                texts, times, now, ChatXmlTexts))
        assertEquals("10:00, waits until you are near each other",
            PhotoModel.bubbleLine(timed(PhotoStatus.WAITING_NEAR, true, ten, ten), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, not sent",
            PhotoModel.bubbleLine(timed(PhotoStatus.NOT_SENT_REFUSED, true, ten, ten), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, not sent: no room on Ali’s phone",
            PhotoModel.bubbleLine(timed(PhotoStatus.NOT_SENT_NO_ROOM, true, ten, ten), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, not sent after 7 days",
            PhotoModel.bubbleLine(timed(PhotoStatus.NOT_SENT_EXPIRED, true, ten, ten), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, receiving 30%",
            PhotoModel.bubbleLine(timed(PhotoStatus.RECEIVING, false, ten, ten).copy(percent = 30),
                texts, times, now, ChatXmlTexts))
        assertEquals("10:00, paused: Ali is out of reach",
            PhotoModel.bubbleLine(timed(PhotoStatus.PAUSED_OUT_OF_REACH, false, ten, ten), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, photo could not be received",
            PhotoModel.bubbleLine(timed(PhotoStatus.FAILED_RECEIVE, false, ten, ten), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, photo could not be received. Ask Ali to send it again.",
            PhotoModel.bubbleLine(timed(PhotoStatus.FAILED_ASK_AGAIN, false, ten, ten), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, a photo from Ali was not taken: photo space full. Delete photos in Settings.",
            PhotoModel.bubbleLine(timed(PhotoStatus.FAILED_SPACE_FULL, false, ten, ten), texts, times, now, ChatXmlTexts))
        // Standing on a line of its own (no time), a status keeps its capital.
        assertEquals("Not sent",
            PhotoModel.bubbleLine(timed(PhotoStatus.NOT_SENT_REFUSED, true, 0, 0), texts, times, now, ChatXmlTexts))
        assertEquals("Photo could not be received",
            PhotoModel.bubbleLine(timed(PhotoStatus.FAILED_RECEIVE, false, 0, 0), texts, times, now, ChatXmlTexts))
        assertEquals("Sending 40%",
            PhotoModel.bubbleLine(timed(PhotoStatus.SENDING, true, 0, 0).copy(percent = 40), texts, times, now, ChatXmlTexts))
        assertEquals("Photo cannot be shown.",
            PhotoModel.bubbleLine(timed(PhotoStatus.CANNOT_SHOW, false, 0, 0), texts, times, now, ChatXmlTexts))
    }

    @Test fun memberLinesUseThePersonalWords() {
        assertEquals("Ali: delivered", PhotoModel.memberLine(PhotoMember("Ali", "sent", null, 100), texts))
        assertEquals("Mina: not sent", PhotoModel.memberLine(PhotoMember("Mina", "failed", "refused"), texts))
        assertEquals("Jo: not sent: no room on Jo’s phone", PhotoModel.memberLine(PhotoMember("Jo", "failed", "no_room"), texts))
        assertEquals("Sam: sending 40%", PhotoModel.memberLine(PhotoMember("Sam", "sending", null, 40), texts))
    }

    @Test fun groupMemberWithoutNameUsesTheChatTitleShortForm() {
        val id = "d4603d76a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6fc83"
        val named = PhotoModel.namedMembers(listOf(
            PhotoMember(id, "sent", null, 100),
            PhotoMember("key-ravi", "sent", null, 100),
        ), mapOf("key-ravi" to "Ravi"))
        assertEquals(ChatModel.name(id, null), named[0].member)
        assertEquals("d4603d76a1b2…", named[0].member)
        assertEquals("Ravi", named[1].member)
        assertEquals("${named[0].member}: delivered", PhotoModel.memberLine(named[0], texts))
    }

    @Test fun talkBackAndAnnouncements() {
        assertEquals("Photo from Ali, received", PhotoModel.talkBackDescription(item(PhotoStatus.RECEIVED, mine = false), texts))
        assertEquals("Photo to Ali, sending, 40 percent", PhotoModel.talkBackDescription(item(PhotoStatus.SENDING, percent = 40), texts))
        assertEquals(0, PhotoModel.announceStep(0, -1))
        assertNull(PhotoModel.announceStep(10, 0))
        assertEquals(25, PhotoModel.announceStep(30, 0))
        assertNull(PhotoModel.announceStep(49, 25))
        assertEquals(50, PhotoModel.announceStep(50, 25))
        assertEquals(100, PhotoModel.announceStep(100, 75))
    }

    @Test fun photoSenderNamesFollowTheContactNamesWhenTheyLoad() {
        val incoming = PhotoItem("id2", mine = false, peerName = "8121340c21cb\u2026",
            status = PhotoStatus.RECEIVED, authorId = "key-ravi")
        val own = PhotoItem("id1", mine = true, peerName = "key-ravi", status = PhotoStatus.SENT)
        val before = PhotoModel.namedPhotos(listOf(incoming, own), "Sam", emptyMap())
        assertEquals(ChatModel.name("key-ravi", null), before[0].peerName)
        assertFalse(before[0].peerName == "Ravi")
        assertEquals("Sam", before[1].peerName)
        val after = PhotoModel.namedPhotos(listOf(incoming, own), "Sam", mapOf("key-ravi" to "Ravi"))
        assertEquals("Ravi", after[0].peerName)
        assertEquals("Sam", after[1].peerName)
        assertEquals("Photo from Ravi, received", PhotoModel.talkBackDescription(after[0], texts))
        val source = File("src/main/java/org/estudely/pathweft/GroupChatActivity.kt").readText()
        assertTrue(source.contains("photos = PhotoModel.namedPhotos(photos, title(), names)"))
    }

    @Test fun retryFollowsTheNodeRow() {
        assertTrue(PhotoModel.canRetry(item(PhotoStatus.NOT_SENT_REFUSED, retry = true)))
        assertTrue(PhotoModel.canRetry(item(PhotoStatus.NOT_SENT_EXPIRED, retry = true)))
        // Point 12: without the node's `retry`, even an expired row gets no Retry.
        assertFalse(PhotoModel.canRetry(item(PhotoStatus.NOT_SENT_EXPIRED)))
        assertFalse(PhotoModel.canRetry(item(PhotoStatus.SENDING, retry = true).copy(mine = false)))
        assertFalse(PhotoModel.canRetry(item(PhotoStatus.FAILED_RECEIVE, mine = false)))
    }

    @Test fun announcementsArePerPhotoItem() {
        val announcer = PhotoAnnouncer()
        assertEquals(0, announcer.step("a", 10))
        assertNull(announcer.step("a", 20))
        assertEquals(25, announcer.step("a", 30))
        // Another photo starts its own steps; a reused row carrying its step over would silence this one.
        assertEquals(25, announcer.step("b", 30))
        assertNull(announcer.step("b", 40))
        announcer.forget("a")
        assertEquals(25, announcer.step("a", 30))
    }

    @Test fun buttonHiddenWithoutTheKindOrTheCommand() {
        assertFalse(PhotoModel.photoButtonVisible(null))
        assertFalse(PhotoModel.photoButtonVisible(ItemCanSend(kinds = emptyList())))
        assertFalse(PhotoModel.photoButtonVisible(ItemCanSend(kinds = listOf("voice"))))
        assertTrue(PhotoModel.photoButtonVisible(ItemCanSend(kinds = listOf("photo"))))
        assertTrue(PhotoModel.photoButtonVisible(ItemCanSend(kinds = listOf("photo", "voice")), kind = "voice"))
        // Point 12: no button while the phone cannot take a send; everybody on the current format takes photos.
        assertFalse(PhotoModel.photoButtonVisible(ItemCanSend(kinds = listOf("photo"), nodeOk = false, nodeReason = "space_full")))
        assertTrue(PhotoModel.photoButtonVisible(ItemCanSend(kinds = listOf("photo"), group = true)))
    }

    @Test fun pickerRouteByAndroidVersion() {
        assertEquals(PhotoModel.PickRoute.MEDIA_PICKER, PhotoModel.pickRoute(37, 0))
        assertEquals(PhotoModel.PickRoute.MEDIA_PICKER, PhotoModel.pickRoute(33, 0))
        assertEquals(PhotoModel.PickRoute.MEDIA_PICKER, PhotoModel.pickRoute(32, 2))
        assertEquals(PhotoModel.PickRoute.MEDIA_PICKER, PhotoModel.pickRoute(30, 2))
        assertEquals(PhotoModel.PickRoute.OPEN_DOCUMENT, PhotoModel.pickRoute(32, 1))
        assertEquals(PhotoModel.PickRoute.OPEN_DOCUMENT, PhotoModel.pickRoute(30, 0))
        assertEquals(PhotoModel.PickRoute.OPEN_DOCUMENT, PhotoModel.pickRoute(29, 9))
        assertEquals(PhotoModel.PickRoute.OPEN_DOCUMENT, PhotoModel.pickRoute(26, 0))
    }

    @Test fun saveRouteByAndroidVersion() {
        assertEquals(PhotoModel.SaveRoute.MEDIA_STORE, PhotoModel.saveRoute(37))
        assertEquals(PhotoModel.SaveRoute.MEDIA_STORE, PhotoModel.saveRoute(29))
        assertEquals(PhotoModel.SaveRoute.CREATE_DOCUMENT, PhotoModel.saveRoute(28))
        assertEquals(PhotoModel.SaveRoute.CREATE_DOCUMENT, PhotoModel.saveRoute(26))
    }

    /** Every error of docs/items-node-contract.md (Errors), for each failure kind (point 8). */
    @Test fun errorsMapToPlainWordsNeverRaw() {
        val specific = mapOf(
            "item_queue_full" to "Too many photos are waiting to send. Wait or delete some.",
            "item_space_full" to "Photo space is full. Delete photos in Settings.",
            "item_too_large" to "This photo is too large.",
        )
        val plainSend = listOf(
            "item_bad_chat", "item_unknown_kind", "item_request_too_large", "item_bad_request", "item_bad_file",
            "item_no_contact", "item_not_member", "item_not_found", "item_not_ready", "item_not_retryable",
            "node is stopped", "item_timeout",
        )
        for ((error, words) in specific) {
            assertEquals(words, PhotoModel.failureText(error, PhotoModel.Failure.SEND, texts))
        }
        for (error in plainSend) {
            assertEquals("send: $error", "Not sent", PhotoModel.failureText(error, PhotoModel.Failure.SEND, texts))
        }
        assertEquals("Not sent", PhotoModel.failureText(null, PhotoModel.Failure.SEND, texts))
        for (error in specific.keys + plainSend) {
            assertEquals("save: $error", "Could not save the photo.", PhotoModel.failureText(error, PhotoModel.Failure.SAVE, texts))
            assertEquals("delete: $error", "Could not delete the photo.", PhotoModel.failureText(error, PhotoModel.Failure.DELETE, texts))
        }
        assertEquals("Could not save the photo.", PhotoModel.failureText(null, PhotoModel.Failure.SAVE, texts))
        assertEquals("Could not delete the photo.", PhotoModel.failureText(null, PhotoModel.Failure.DELETE, texts))
    }

    @Test fun previewAndSpaceWords() {
        assertEquals(
            "About 180 KB. Location and other details are removed.",
            PhotoModel.previewDetails(180 * 1024, texts),
        )
        assertEquals(
            "It goes over the internet if you are not near Ali.",
            PhotoModel.previewWaitsNear("Ali", texts, PhotoModel.PhotoNet.ONLINE),
        )
        assertEquals(
            "It waits until you are near Ali, or turn on Internet.",
            PhotoModel.previewWaitsNear("Ali", texts, PhotoModel.PhotoNet.OFF),
        )
        assertEquals(
            "It waits until you are near Ali.",
            PhotoModel.previewWaitsNear("Ali", texts, PhotoModel.PhotoNet.WAITING),
        )
        assertEquals(PhotoModel.PhotoNet.ONLINE, PhotoModel.netMode(InternetModel(JSONObject().put("enabled", true).put("state", "on"))))
        assertEquals(PhotoModel.PhotoNet.OFF, PhotoModel.netMode(InternetModel(JSONObject().put("enabled", false).put("state", "off"))))
        assertEquals(PhotoModel.PhotoNet.OFF, PhotoModel.netMode(InternetModel(JSONObject())))
        assertEquals(PhotoModel.PhotoNet.WAITING, PhotoModel.netMode(InternetModel(
            JSONObject().put("enabled", true).put("state", "waiting_network").put("network", JSONObject().put("reason", "roaming")))))
        assertEquals(PhotoModel.PhotoNet.WAITING, PhotoModel.netMode(InternetModel(
            JSONObject().put("enabled", true).put("state", "checking"))))
        assertEquals("Photos use 0 B on this phone.", PhotoModel.spaceText(0, texts))
        assertEquals("3.2 MB", PhotoModel.sizeWords(3_355_443))
        assertEquals("512 B", PhotoModel.sizeWords(512))
        assertEquals("2 KB", PhotoModel.sizeWords(2048))
    }

    @Test fun storeAndInternetWordsForOwnPhotos() {
        // Internet on: waiting before the store copy or a retry, uploading, then stored.
        assertEquals("waits to send",
            PhotoModel.statusLine(item(PhotoStatus.WAITING_NEAR, internetOn = true), texts))
        assertEquals("sending over the internet",
            PhotoModel.statusLine(item(PhotoStatus.WAITING_NEAR, store = "uploading"), texts))
        assertEquals("sending over the internet",
            PhotoModel.statusLine(item(PhotoStatus.SENDING, store = "uploading", percent = 40), texts))
        assertEquals("waiting for Ali’s phone",
            PhotoModel.statusLine(item(PhotoStatus.WAITING_NEAR, store = "stored"), texts))
        // A stored copy can be fetched any time: no "near" words.
        assertEquals("waiting for Ali’s phone",
            PhotoModel.statusLine(item(PhotoStatus.WAITING_NEAR, store = "stored", internetOn = true), texts))
        // Voice messages stay nearby only, even with Internet on.
        assertEquals("waits until you are near each other",
            PhotoModel.statusLine(item(PhotoStatus.WAITING_NEAR, kind = "voice", internetOn = true), texts))
        // Internet off or not usable now (roaming, no network): today's waiting words.
        assertEquals("waits until you are near each other",
            PhotoModel.statusLine(item(PhotoStatus.WAITING_NEAR, internetOn = false), texts))
        assertEquals("sending 40%",
            PhotoModel.statusLine(item(PhotoStatus.SENDING, percent = 40), texts))
    }

    @Test fun storeAndInternetWordsForIncomingPhotos() {
        assertEquals("receiving over the internet",
            PhotoModel.statusLine(item(PhotoStatus.RECEIVING, mine = false, percent = 30, store = "downloading"), texts))
        // A stored copy accepted but not being fetched now: not "Ali out of reach".
        assertEquals("receiving over the internet",
            PhotoModel.statusLine(item(PhotoStatus.PAUSED_OUT_OF_REACH, mine = false, store = "waiting"), texts))
        assertEquals("receiving over the internet",
            PhotoModel.statusLine(item(PhotoStatus.PAUSED_OUT_OF_REACH, mine = false, store = "downloading"), texts))
        assertEquals("paused: Ali is out of reach",
            PhotoModel.statusLine(item(PhotoStatus.PAUSED_OUT_OF_REACH, mine = false), texts))
        assertEquals("received over the internet",
            PhotoModel.statusLine(item(PhotoStatus.RECEIVED, mine = false, over = "internet"), texts))
        assertEquals("received", PhotoModel.statusLine(item(PhotoStatus.RECEIVED, mine = false), texts))
        // Voice stays nearby and has no internet arrival words.
        assertEquals("receiving 30%",
            PhotoModel.statusLine(item(PhotoStatus.RECEIVING, mine = false, percent = 30, kind = "voice"), texts))
        assertEquals("received",
            PhotoModel.statusLine(item(PhotoStatus.RECEIVED, mine = false, kind = "voice", over = "internet"), texts))
    }

    @Test fun groupWordingStaysRightOverTheInternet() {
        // Direct and group both keep "delivered to N of M"; a store upload does not change it.
        assertEquals("delivered to 2 of 5",
            PhotoModel.statusLine(item(PhotoStatus.SENT, sentCount = 2, recipientsTotal = 5, store = "stored", internetOn = true), texts))
        assertEquals("delivered",
            PhotoModel.statusLine(item(PhotoStatus.SENT, sentCount = 5, recipientsTotal = 5), texts))
        assertEquals("delivered",
            PhotoModel.statusLine(item(PhotoStatus.SENT, sentCount = 1, recipientsTotal = 1), texts))
        assertEquals("delivered",
            PhotoModel.statusLine(item(PhotoStatus.SENT, mine = false, over = "internet"), texts))
        assertEquals("Ali: waits to send",
            PhotoModel.memberLine(PhotoMember("Ali", "waiting", null, 0), texts, internetOn = true))
        assertEquals("Ali: waits to send",
            PhotoModel.memberLine(PhotoMember("Ali", "waiting", null, 0, store = "waiting"), texts))
        assertEquals("Ali: waits until you are near each other",
            PhotoModel.memberLine(PhotoMember("Ali", "waiting", null, 0), texts))
        assertEquals("Ali: waits until you are near each other",
            PhotoModel.memberLine(PhotoMember("Ali", "waiting", null, 0), texts, internetOn = true, kind = "voice"))
        assertEquals("Ali: sending over the internet",
            PhotoModel.memberLine(PhotoMember("Ali", "sending", null, 40, store = "uploading"), texts))
        assertEquals("Ali: waiting for Ali’s phone",
            PhotoModel.memberLine(PhotoMember("Ali", "waiting", null, 0, store = "stored"), texts))
        assertEquals("Ali: delivered", PhotoModel.memberLine(PhotoMember("Ali", "sent", null, 100), texts))
    }

    @Test fun storeFieldsParsedFromTheNodeRow() {
        val sentStored = PhotoModel.parseRow(JSONObject()
            .put("id", "p1").put("kind", "photo").put("own", true).put("author", "me")
            .put("state", "waiting").put("store", "stored").put("recipients_total", 1), "Ali", internetOn = true)
        assertEquals("stored", sentStored.store)
        assertNull(sentStored.over)
        assertEquals("waiting for Ali’s phone", PhotoModel.statusLine(sentStored, texts))
        val sentUploading = PhotoModel.parseRow(JSONObject()
            .put("id", "p2").put("kind", "photo").put("own", true)
            .put("state", "waiting").put("store", "uploading"), "Ali", internetOn = true)
        assertEquals("sending over the internet", PhotoModel.statusLine(sentUploading, texts))
        val nearbyWaiting = PhotoModel.parseRow(JSONObject()
            .put("id", "p3").put("kind", "photo").put("own", true).put("state", "waiting"), "Ali", internetOn = false)
        assertNull(nearbyWaiting.store)
        assertEquals("waits until you are near each other", PhotoModel.statusLine(nearbyWaiting, texts))
        val internetWaiting = PhotoModel.parseRow(JSONObject()
            .put("id", "p4").put("kind", "photo").put("own", true).put("state", "waiting"), "Ali", internetOn = true)
        assertEquals("waits to send", PhotoModel.statusLine(internetWaiting, texts))
        val downloading = PhotoModel.parseRow(JSONObject()
            .put("id", "p5").put("kind", "photo").put("own", false).put("author", "ali")
            .put("state", "paused").put("store", "downloading"), "Ali")
        assertEquals("downloading", downloading.store)
        assertEquals("receiving over the internet", PhotoModel.statusLine(downloading, texts))
        val receivedInternet = PhotoModel.parseRow(JSONObject()
            .put("id", "p6").put("kind", "photo").put("own", false).put("author", "ali")
            .put("state", "received").put("over", "internet"), "Ali")
        assertEquals("internet", receivedInternet.over)
        assertEquals("received over the internet", PhotoModel.statusLine(receivedInternet, texts))
        val receivedNear = PhotoModel.parseRow(JSONObject()
            .put("id", "p7").put("kind", "photo").put("own", false).put("author", "ali")
            .put("state", "received"), "Ali")
        assertNull(receivedNear.over)
        assertEquals("received", PhotoModel.statusLine(receivedNear, texts))
        // Unknown values are ignored, never shown raw.
        val odd = PhotoModel.parseRow(JSONObject()
            .put("id", "p8").put("kind", "photo").put("own", false).put("state", "received")
            .put("over", "store").put("store", "secret-token"), "Ali")
        assertNull(odd.store)
        assertNull(odd.over)
        assertEquals("received", PhotoModel.statusLine(odd, texts))
    }

    @Test fun bubbleLineShowsInternetWordsAfterTheTime() {
        val times = ChatTimes(ZoneId.of("UTC"), Locale.ENGLISH, true)
        val now = Instant.parse("2026-12-30T12:00:00Z").toEpochMilli()
        val ten = Instant.parse("2026-12-30T10:00:00Z").toEpochMilli()
        fun timed(status: PhotoStatus, mine: Boolean, store: String? = null, over: String? = null, internetOn: Boolean = false) =
            item(status, mine = mine, store = store, over = over, internetOn = internetOn)
                .copy(sentAtMs = ten, createdMs = ten)
        assertEquals("10:00, sending over the internet",
            PhotoModel.bubbleLine(timed(PhotoStatus.WAITING_NEAR, true, store = "uploading"), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, waiting for Ali’s phone",
            PhotoModel.bubbleLine(timed(PhotoStatus.WAITING_NEAR, true, store = "stored"), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, waits to send",
            PhotoModel.bubbleLine(timed(PhotoStatus.WAITING_NEAR, true, internetOn = true), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, receiving over the internet",
            PhotoModel.bubbleLine(timed(PhotoStatus.RECEIVING, false, store = "downloading"), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, received over the internet",
            PhotoModel.bubbleLine(timed(PhotoStatus.RECEIVED, false, over = "internet"), texts, times, now, ChatXmlTexts))
        assertEquals("10:00, arrived 10:05, received over the internet",
            PhotoModel.bubbleLine(timed(PhotoStatus.RECEIVED, false, over = "internet").copy(createdMs = ten + 300_000L),
                texts, times, now, ChatXmlTexts))
    }

    @Test fun everyPhotoTextIsInTheResourceFile() {
        for (id in PhotoMsg.values()) assertTrue(id.name, PhotoXmlTexts.has(photoTextName(id)))
        assertEquals(PhotoMsg.values().size, PHOTO_STRINGS.size)
        assertEquals("Photo cannot be shown.", PhotoXmlTexts.strings.getValue("photo_cannot_show"))
        assertEquals("waits until you are near Ali",
            String.format(Locale.ENGLISH, PhotoXmlTexts.strings.getValue("photo_waits_near_you"), "Ali"))
    }

    @Test fun fakeNodeFollowsTheContract() {
        val off = FakePhotoNode()
        assertFalse(PhotoModel.photoButtonVisible(off.canSend("peer", group = false)))
        assertNull(off.sendPhoto("peer", false, "photo", byteArrayOf(1), byteArrayOf(2), 10, 10))

        val fake = FakePhotoNode(photosEnabled = true, nearby = true)
        assertTrue(PhotoModel.photoButtonVisible(fake.canSend("peer", group = false)))
        assertTrue(fake.nearbyNow("peer", group = false))
        val revision0 = fake.revision()
        val thumb = byteArrayOf(9, 9, 9)
        val data = ByteArray(1000) { 7 }
        val id = fake.sendPhoto("peer", false, "photo", thumb, data, 1280, 960)
        assertNotNull(id)
        assertTrue(fake.revision() > revision0)
        assertEquals(1, fake.listPhotos("peer", group = false)!!.size)
        assertEquals(PhotoStatus.SENDING, fake.listPhotos("peer", group = false)!![0].status)
        assertTrue(thumb.contentEquals(fake.readPhotoBytes(id!!, thumbnail = true)!!))
        assertTrue(data.contentEquals(fake.readPhotoBytes(id, thumbnail = false)!!))
        assertTrue(fake.sentThumbnails.single().contentEquals(thumb))
        assertTrue(fake.photoSpaceBytes() == 1003L)
        assertTrue(fake.retryPhoto(id))
        assertNull(fake.sendPhoto("peer", false, "photo", thumb, ByteArray(0), 1, 1))
        assertTrue(fake.deletePhoto(id))
        assertEquals(0, fake.listPhotos("peer", group = false)!!.size)
        fake.add(item(PhotoStatus.RECEIVED, mine = false), data, thumb)
        assertTrue(fake.photoSpaceBytes() > 0)
        assertTrue(fake.deleteAllPhotos())
        assertEquals(0L, fake.photoSpaceBytes())
    }

    @Test fun fakePagesLikeTheNode() {
        val fake = FakePhotoNode(photosEnabled = true)
        assertTrue(fake.supported())
        assertFalse(FakePhotoNode().supported())
        for (n in 1..5) fake.add(item(PhotoStatus.RECEIVED, mine = false).copy(id = "p$n", createdMs = n * 1000L), byteArrayOf(n.toByte()))
        // Node pages newest first; the fake hands back each page oldest first, with the total.
        assertEquals(listOf("p4", "p5"), fake.listPhotos("Ali", false, 0, 2)!!.map { it.id })
        assertEquals(listOf("p2", "p3"), fake.listPhotos("Ali", false, 2, 2)!!.map { it.id })
        assertEquals(listOf("p1"), fake.listPhotos("Ali", false, 4, 2)!!.map { it.id })
        assertEquals(5, fake.totalPhotos("Ali", false))
    }

    @Test fun itemEventsParseForArrivals() {
        val events = org.json.JSONArray().apply {
            put(JSONObject().put("event", "item_received").put("details",
                JSONObject().put("id", "aa11").put("kind", "photo").put("author", "ali-id").put("contact", "ali-id")))
            put(JSONObject().put("event", "item_received").put("details",
                JSONObject().put("id", "bb22").put("kind", "voice").put("author", "mina-id").put("group", "g-id")))
            put(JSONObject().put("event", "items_changed").put("details", JSONObject().put("revision", 9)))
            put(JSONObject().put("event", "session_opened").put("details", JSONObject()))
        }
        val arrivals = ChatInbox.arrivals(events)
        assertTrue(arrivals.changed)
        assertTrue(arrivals.itemsChanged)
        assertEquals(listOf(ChatInbox.ItemArrival("aa11", "photo", "ali-id")), arrivals.items[ChatKey("ali-id", false)])
        assertEquals(listOf(ChatInbox.ItemArrival("bb22", "voice", "mina-id")), arrivals.items[ChatKey("g-id", true)])
    }

    @Test fun arrivalStoreKeepsLastAndUnseen() {
        val store = PhotoArrivalStore(FakePrefs())
        val key = ChatKey("ali-id", false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", "ali-id", false, 100))
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", "ali-id", false, 100)) // a repeat drain
        store.record(key, PhotoArrivalStore.Stored("p2", "photo", "ali-id", false, 200))
        assertEquals("p2", store.last(key)?.id)
        assertEquals("Photo", PhotoEventWords.preview(store.last(key)!!, "Photo", "Voice message", youFormat))
        assertEquals(2, store.unseen(key, emptySet()).size)
        assertEquals(listOf("p2"), store.unseen(key, setOf("p1")).map { it.id })
        // Seen photo ids are kept here (point 2): marking twice is a no-op the second time.
        assertTrue(store.markSeen(key, setOf("p1")))
        assertFalse(store.markSeen(key, setOf("p1")))
        assertEquals(setOf("p1"), store.seenIds(key))
        assertEquals(listOf("p2"), store.unseen(key, store.seenIds(key)).map { it.id })
        // The seen list is bounded: the eldest ids fall out first.
        store.markSeen(key, (1..300).map { "s$it" }.toSet())
        assertEquals(PhotoArrivalStore.MAX_SEEN, store.seenIds(key).size)
        assertFalse("s1" in store.seenIds(key))
        store.record(ChatKey("g", true), PhotoArrivalStore.Stored("v1", "voice", "minan", true, 300))
        assertEquals("You: Voice message", PhotoEventWords.preview(store.last(ChatKey("g", true))!!, "Photo", "Voice message", youFormat))
        store.forget(key)
        assertNull(store.last(key))
    }

    @Test fun ownPhotoAndOwnVoiceNeverAddToUnread() {
        val store = PhotoArrivalStore(FakePrefs())
        val personal = ChatKey("ali-id", false)
        val group = ChatKey("g-id", true)
        store.record(personal, PhotoArrivalStore.Stored("p1", "photo", "", true, 100))
        store.record(personal, PhotoArrivalStore.Stored("v1", "voice", "", true, 110))
        store.record(group, PhotoArrivalStore.Stored("gp", "photo", "", true, 120))
        store.record(group, PhotoArrivalStore.Stored("gv", "voice", "", true, 130))
        assertTrue(store.unseen(personal, store.seenIds(personal)).isEmpty())
        assertTrue(store.unseen(group, store.seenIds(group)).isEmpty())
        // The preview still shows the owner's own last item.
        assertEquals("You: Voice message", PhotoEventWords.preview(store.last(group)!!, "Photo", "Voice message", youFormat))
    }

    @Test fun oneReceivedAddsOneUntilTheChatIsOpened() {
        val store = PhotoArrivalStore(FakePrefs())
        val key = ChatKey("ali-id", false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", "ali-id", false, 100))
        assertEquals(1, store.unseen(key, store.seenIds(key)).size)
        // Opening the chat clears it, also an older received row that is not on the first page.
        store.record(key, PhotoArrivalStore.Stored("old", "photo", "ali-id", false, 50))
        store.record(key, PhotoArrivalStore.Stored("v1", "voice", "ali-id", false, 120))
        assertEquals(3, store.unseen(key, store.seenIds(key)).size)
        assertTrue(store.markReceivedSeen(key))
        assertTrue(store.unseen(key, store.seenIds(key)).isEmpty())
        assertFalse(store.markReceivedSeen(key))
        val group = ChatKey("g-id", true)
        store.record(group, PhotoArrivalStore.Stored("gv", "voice", "minan", false, 200))
        assertEquals(1, store.unseen(group, store.seenIds(group)).size)
        assertTrue(store.markReceivedSeen(group))
        assertTrue(store.unseen(group, store.seenIds(group)).isEmpty())
    }

    @Test fun stuckOldOwnRowsAreHealed() {
        val prefs = FakePrefs()
        val key = ChatKey("ali-id", false)
        val rows = org.json.JSONArray()
            .put(JSONObject().put("id", "stuck-photo").put("kind", "photo").put("author", "").put("own", true).put("time", 100))
            .put(JSONObject().put("id", "stuck-voice").put("kind", "voice").put("author", "").put("own", true).put("time", 110))
            .put(JSONObject().put("id", "real").put("kind", "photo").put("author", "ali-id").put("own", false).put("time", 120))
        prefs.map["rows"] = JSONObject().put(key.storageKey, rows).toString()
        val store = PhotoArrivalStore(prefs)
        assertEquals(listOf("real"), store.unseen(key, store.seenIds(key)).map { it.id })
        assertTrue(store.markReceivedSeen(key))
        assertTrue(store.unseen(key, store.seenIds(key)).isEmpty())
    }

    @Test fun previewReadsYouPhotoFromTheRealResource() {
        val store = PhotoArrivalStore(FakePrefs())
        val key = ChatKey("ali-id", false)
        val photoWord = PhotoXmlTexts.strings.getValue("photo_notice")
        val voiceWord = PhotoXmlTexts.strings.getValue("photo_notice_voice")
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", "", true, 100))
        assertEquals("You: Photo", PhotoEventWords.preview(store.last(key)!!, photoWord, voiceWord, youFormat))
        store.record(key, PhotoArrivalStore.Stored("v1", "voice", "", true, 200))
        assertEquals("You: Voice message", PhotoEventWords.preview(store.last(key)!!, photoWord, voiceWord, youFormat))
    }

    @Test fun noValueTextIsTrimmedByAndroid() {
        val values = File("src/main/res").listFiles { file -> file.isDirectory && file.name.startsWith("values") }.orEmpty()
        val parser = DocumentBuilderFactory.newInstance().newDocumentBuilder()
        for (dir in values) for (file in dir.listFiles { f -> f.extension == "xml" }.orEmpty()) {
            val root = parser.parse(file).documentElement
            for (tag in listOf("string", "item")) {
                val nodes = root.getElementsByTagName(tag)
                for (i in 0 until nodes.length) {
                    val element = nodes.item(i) as Element
                    val text = element.textContent
                    assertEquals("${file.name}: ${element.getAttribute("name")}", text.trim(), text)
                }
            }
        }
    }

    @Test fun onlyUnknownCommandTurnsPhotosOff() {
        assertTrue(isUnknownItemCommand("unknown variant `item_revision`, expected one of"))
        assertTrue(isUnknownItemCommand("unknown field `kind`"))
        assertFalse(isUnknownItemCommand("node is stopped"))
        assertFalse(isUnknownItemCommand("item_timeout"))
        assertFalse(isUnknownItemCommand(null))
        val backoff = ProbeBackoff()
        assertEquals(listOf(5_000L, 10_000L, 20_000L, 40_000L, 60_000L, 60_000L),
            List(6) { backoff.delayMs() })
        backoff.reset()
        assertEquals(5_000L, backoff.delayMs())
    }

    @Test fun itemReceivedSurvivesABurstOfOtherEvents() {
        val history = EventHistory()
        history.add(JSONObject().put("event", "item_received").put("details", JSONObject().put("id", "aa11")))
        for (n in 0 until 80) history.add(JSONObject().put("event", "session_opened").put("n", n))
        val kept = history.all()
        var found = false
        for (i in 0 until kept.length()) if (kept.optJSONObject(i)?.optString("event") == "item_received") found = true
        assertTrue("item_received evicted by the burst", found)
    }

    @Test fun captionCleaningPreviewMarkingAndCopyMatchTheRules() {
        val max: String = (0 until PhotoModel.MAX_CAPTION_CHARS)
            .map { Character.toChars(0x1F300 + it).concatToString() }.joinToString("")
        assertEquals(500, max.codePointCount(0, max.length))
        assertEquals(2000, max.toByteArray().size)
        assertEquals(max, PhotoModel.cleanCaption(max))
        assertEquals(max + "…", PhotoModel.cleanCaption(max + "extra"))
        val dirty = "  Line one\n\n\nLine two\u0007\u202E \uD83D\uDE00\t "
        assertEquals("Line one\n\nLine two \uD83D\uDE00", PhotoModel.cleanCaption(dirty))
        assertEquals("", PhotoModel.cleanCaption(" \u0000\u202E\t\n "))
        assertEquals("Line one Line two \uD83D\uDE00", PhotoModel.captionPreview(dirty))
        assertEquals("Photo", PhotoModel.markedCaption("Photo", null))
        assertEquals("Photo", PhotoModel.markedCaption("Photo", "   "))
        assertEquals("Photo: Line one Line two \uD83D\uDE00", PhotoModel.markedCaption("Photo", dirty))
        val captionItem = item(PhotoStatus.RECEIVED, mine = false).copy(caption = "Hi\nthere")
        assertEquals("Hi\nthere", PhotoModel.copyCaption(captionItem))
        assertNull(PhotoModel.copyCaption(captionItem.copy(caption = "  ")))
        assertNull(PhotoModel.copyCaption(captionItem.copy(kind = "voice")))
        // parseRow cleans and keeps the caption; sendPhoto stores the cleaned caption in the fake.
        val row = JSONObject()
            .put("id", "p1").put("own", false).put("state", "received").put("kind", "photo")
            .put("caption", dirty)
        assertEquals("Line one\n\nLine two \uD83D\uDE00", PhotoModel.parseRow(row, "peer").caption)
        val fake = FakePhotoNode(photosEnabled = true)
        val thumb = byteArrayOf(1, 2, 3)
        val data = byteArrayOf(4, 5, 6, 7)
        val id = fake.sendPhoto("peer", false, "photo", thumb, data, 2, 2, caption = dirty)
        assertNotNull(id)
        assertEquals("Line one\n\nLine two \uD83D\uDE00", fake.listPhotos("peer", false)!!.single().caption)
        // The arrival event carries the caption into ChatInbox.
        val events = org.json.JSONArray().put(JSONObject().put("event", "item_received").put("details",
            JSONObject().put("id", "aa11").put("kind", "photo").put("author", "ali")
                .put("contact", "ali").put("caption", "arrived caption")))
        assertEquals("arrived caption",
            ChatInbox.arrivals(events).items[ChatKey("ali", false)]!!.single().caption)
    }

    @Test fun arrivalStoreCaptionStaysInMemoryAndColdLookupRemembersIt() {
        val prefs = FakePrefs()
        val store = PhotoArrivalStore(prefs)
        val key = ChatKey("ali", false)
        store.record(key, PhotoArrivalStore.Stored("p1", "photo", "ali", false, 100, "first caption"))
        assertEquals("Photo: first caption",
            PhotoEventWords.preview(store.last(key)!!, "Photo", "Voice message", youFormat))
        // A new store over the same preferences has no caption until the cold lookup says it.
        val cold = PhotoArrivalStore(prefs)
        assertNull(cold.last(key)!!.caption)
        assertEquals("Photo", PhotoEventWords.preview(cold.last(key)!!, "Photo", "Voice message", youFormat))
        cold.rememberCaption("p1", "from item_list")
        assertEquals("Photo: from item_list",
            PhotoEventWords.preview(cold.last(key)!!, "Photo", "Voice message", youFormat))
        // Without a caption the plain photo word stays; own photos are marked the same way.
        val own = ChatKey("ravi", false)
        cold.record(own, PhotoArrivalStore.Stored("p2", "photo", "", true, 200, ""))
        assertEquals("You: Photo", PhotoEventWords.preview(cold.last(own)!!, "Photo", "Voice message", youFormat))
        cold.record(own, PhotoArrivalStore.Stored("p3", "photo", "", true, 300, "mine"))
        assertEquals("You: Photo: mine", PhotoEventWords.preview(cold.last(own)!!, "Photo", "Voice message", youFormat))
        cold.forgetItem("p1")
        assertNull(cold.last(key))
        cold.forgetItem("p3")
        assertEquals("p2", cold.last(own)?.id)
    }
}

/** A minimal in-memory SharedPreferences for the arrival store test. */
internal class FakePrefs : android.content.SharedPreferences {
    val map = mutableMapOf<String, Any?>()
    override fun getAll(): MutableMap<String, *> = map.toMutableMap()
    override fun getString(key: String, defValue: String?): String? = map[key] as? String ?: defValue
    override fun getStringSet(key: String, defValues: MutableSet<String>?): MutableSet<String>? =
        @Suppress("UNCHECKED_CAST") (map[key] as? MutableSet<String>) ?: defValues
    override fun getInt(key: String, defValue: Int): Int = map[key] as? Int ?: defValue
    override fun getLong(key: String, defValue: Long): Long = map[key] as? Long ?: defValue
    override fun getFloat(key: String, defValue: Float): Float = map[key] as? Float ?: defValue
    override fun getBoolean(key: String, defValue: Boolean): Boolean = map[key] as? Boolean ?: defValue
    override fun contains(key: String): Boolean = key in map
    override fun edit(): android.content.SharedPreferences.Editor = FakeEditor()
    override fun registerOnSharedPreferenceChangeListener(
        l: android.content.SharedPreferences.OnSharedPreferenceChangeListener?) { }
    override fun unregisterOnSharedPreferenceChangeListener(
        l: android.content.SharedPreferences.OnSharedPreferenceChangeListener?) { }

    inner class FakeEditor : android.content.SharedPreferences.Editor {
        private val puts = mutableMapOf<String, Any?>()
        private var clear = false
        override fun putString(key: String, value: String?) = apply { puts[key] = value }
        override fun putStringSet(key: String, values: MutableSet<String>?) = apply { puts[key] = values }
        override fun putInt(key: String, value: Int) = apply { puts[key] = value }
        override fun putLong(key: String, value: Long) = apply { puts[key] = value }
        override fun putFloat(key: String, value: Float) = apply { puts[key] = value }
        override fun putBoolean(key: String, value: Boolean) = apply { puts[key] = value }
        override fun remove(key: String) = apply { puts[key] = null }
        override fun clear() = apply { clear = true }
        override fun commit(): Boolean { applyNow(); return true }
        override fun apply() { applyNow() }
        private fun applyNow() {
            if (clear) map.clear()
            for ((k, v) in puts) if (v == null) map.remove(k) else map[k] = v
        }
    }

    @Test fun deletingPhotosClearsArrivalPreviewsAndUnreadCounts() {
        val store = PhotoArrivalStore(FakePrefs())
        val one = ChatKey("ali-id", false)
        val two = ChatKey("g-id", true)
        store.record(one, PhotoArrivalStore.Stored("p1", "photo", "ali-id", false, 100))
        store.record(one, PhotoArrivalStore.Stored("p2", "photo", "ali-id", false, 200))
        store.record(two, PhotoArrivalStore.Stored("p3", "photo", "g-id", false, 300))
        store.markSeen(one, setOf("p1"))
        store.forgetItem("p1")
        assertEquals(listOf("p2"), store.unseen(one, emptySet()).map { it.id })
        assertFalse("p1" in store.seenIds(one))
        assertEquals("p3", store.last(two)?.id)
        store.clear()
        assertNull(store.last(one))
        assertNull(store.last(two))
        assertTrue(store.unseen(one, emptySet()).isEmpty())
        assertTrue(store.unseen(two, emptySet()).isEmpty())
    }

    @Test fun onlyPhotoRowsAreListed() {
        assertTrue(isPhotoItemRow(JSONObject().put("kind", "photo")))
        assertTrue(isPhotoItemRow(JSONObject()))
        assertFalse(isPhotoItemRow(JSONObject().put("kind", "voice")))
    }

}
