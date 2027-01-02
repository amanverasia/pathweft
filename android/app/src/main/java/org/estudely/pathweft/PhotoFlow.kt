package org.estudely.pathweft

import android.app.Activity
import android.app.AlertDialog
import android.content.ContentValues
import android.content.Intent
import android.media.ExifInterface
import android.provider.MediaStore
import android.net.Uri
import android.os.Build
import android.provider.MediaStore.Images
import android.widget.Toast
import java.util.UUID
import java.util.concurrent.Executors

/*
 * Picking a photo, showing it before it is sent, saving one to the gallery and deleting one (design sections 4.5,
 * 5 and 7). The picker needs no storage permission on any version. Reading, EXIF and re-encoding, and saving all
 * run on a background thread; the main thread only draws. Nothing is written to shared storage except by Save to
 * gallery, and no file name or image content is logged.
 */

internal object PhotoFlow {
    const val REQUEST_PICK = 0x5068 // "Ph"
    const val REQUEST_SEND = 0x506A // the full-screen send page

    private val worker = Executors.newSingleThreadExecutor { task ->
        Thread(task, "photo-prepare").apply { isDaemon = true }
    }

    /** The SDK extension number for [Build.VERSION_CODES.R]'s family, for the picker route on API 30–32. */
    fun sdkExtension(): Int = if (Build.VERSION.SDK_INT >= 30) {
        try {
            android.os.ext.SdkExtensions.getExtensionVersion(Build.VERSION_CODES.R)
        } catch (_: Exception) {
            0
        }
    } else 0

    fun pickRoute(): PhotoModel.PickRoute =
        PhotoModel.pickRoute(Build.VERSION.SDK_INT, sdkExtension())

    /** The system picker for one image. No permission is asked or needed. */
    fun pickIntent(route: PhotoModel.PickRoute = pickRoute()): Intent = when (route) {
        PhotoModel.PickRoute.MEDIA_PICKER -> Intent(MediaStore.ACTION_PICK_IMAGES).apply {
            // One image is what it gives without EXTRA_PICK_IMAGES_MAX; a maximum of 1 is refused.
            type = "image/*"
        }
        PhotoModel.PickRoute.OPEN_DOCUMENT -> Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            type = "image/*"
            addCategory(Intent.CATEGORY_OPENABLE)
            putExtra(Intent.EXTRA_ALLOW_MULTIPLE, false)
        }
    }

    fun launch(activity: Activity) {
        try {
            activity.startActivityForResult(pickIntent(), REQUEST_PICK)
        } catch (_: Exception) {
            Toast.makeText(activity, R.string.photo_not_a_photo, Toast.LENGTH_LONG).show()
        }
    }

    /**
     * A picker answer: prepare the photo off the main thread (keeping the good-resolution source for the editor),
     * install the in-process session and open the full-screen send page. True when it was our picker request.
     */
    fun onPickResult(
        activity: Activity, requestCode: Int, resultCode: Int, data: Intent?,
        peerName: String, nearby: Boolean, internetNet: PhotoModel.PhotoNet = PhotoModel.PhotoNet.WAITING,
    ): Boolean {
        if (requestCode != REQUEST_PICK) return false
        if (resultCode != Activity.RESULT_OK) return true
        val uri = data?.data ?: data?.clipData?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.uri ?: return true
        val texts = ResourcePhotoTexts(activity.resources)
        worker.execute {
            val result = prepareFrom(activity, uri)
            activity.runOnUiThread {
                if (activity.isFinishing || activity.isDestroyed) {
                    (result as? PhotoPrepSourceResult.Ready)?.source?.let { if (!it.isRecycled) it.recycle() }
                    return@runOnUiThread
                }
                when (result) {
                    is PhotoPrepSourceResult.Ready -> openSendPage(activity, result, peerName, nearby, texts, internetNet)
                    is PhotoPrepSourceResult.Refused -> Toast.makeText(
                        activity, PhotoModel.failureText(result.failure, texts), Toast.LENGTH_LONG,
                    ).show()
                }
            }
        }
        return true
    }

    fun openSendPage(
        activity: Activity, result: PhotoPrepSourceResult.Ready, peerName: String, nearby: Boolean, texts: PhotoTexts,
        internetNet: PhotoModel.PhotoNet = PhotoModel.PhotoNet.WAITING,
    ) {
        val token = UUID.randomUUID().toString()
        val session = PhotoSendSession(token, result.source, result.photo, peerName, nearby, Look(activity).semibold, internetNet)
        PhotoSendHolder.install(session)
        val intent = Intent(activity, PhotoSendActivity::class.java).putExtra(PhotoSendActivity.EXTRA_TOKEN, token)
        try {
            activity.startActivityForResult(intent, REQUEST_SEND)
        } catch (_: Exception) {
            PhotoSendHolder.cancel(token)
            Toast.makeText(activity, texts.text(PhotoMsg.CANNOT_SHOW), Toast.LENGTH_LONG).show()
        }
    }

    /** The send page's answer: the edited photo and caption for sending, taken once. Only the token crosses. */
    fun takeSendResult(resultCode: Int, data: Intent?): PhotoSendResult? {
        if (resultCode != Activity.RESULT_OK) return null
        val token = data?.getStringExtra(PhotoSendActivity.EXTRA_TOKEN) ?: return null
        return PhotoSendHolder.takeResult(token)
    }

    /** The bytes of one picked file and its EXIF orientation, or why it could not be read. */
    sealed interface PickRead {
        data class Ok(val bytes: ByteArray, val orientation: Int) : PickRead
        object TooLarge : PickRead
        object Failed : PickRead
    }

    /**
     * Read a picked file off the main thread: EXIF orientation from the header, then the bytes up to
     * [PhotoLimits.PICK_MAX_BYTES]. Shared by photo sending and a picture in a made page (no permission).
     */
    fun readPicked(activity: Activity, uri: Uri): PickRead {
        return try {
            val resolver = activity.contentResolver
            var orientation = ExifInterface.ORIENTATION_NORMAL
            try {
                resolver.openInputStream(uri)?.use { input ->
                    // ExifInterface(InputStream) reads the header only; the pixels are decoded from a fresh stream.
                    orientation = ExifInterface(input).getAttributeInt(
                        ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL,
                    )
                }
            } catch (_: Exception) {
                // No readable EXIF (a PNG, say): orientation stays normal and the decode decides.
            }
            val bytes = resolver.openInputStream(uri)?.use { input ->
                val out = java.io.ByteArrayOutputStream()
                val buffer = ByteArray(64 * 1024)
                var total = 0
                while (true) {
                    val read = input.read(buffer)
                    if (read < 0) break
                    total += read
                    if (total > PhotoLimits.PICK_MAX_BYTES) return PickRead.TooLarge
                    out.write(buffer, 0, read)
                }
                out.toByteArray()
            } ?: return PickRead.Failed
            PickRead.Ok(bytes, orientation)
        } catch (_: OutOfMemoryError) {
            PickRead.TooLarge
        } catch (_: Exception) {
            PickRead.Failed
        }
    }

    private fun prepareFrom(activity: Activity, uri: Uri): PhotoPrepSourceResult {
        return try {
            when (val read = readPicked(activity, uri)) {
                is PickRead.Ok -> PhotoPrep.prepareWithSource(read.bytes, read.orientation)
                PickRead.TooLarge -> PhotoPrepSourceResult.Refused(PhotoPrepFailure.TOO_LARGE)
                PickRead.Failed -> PhotoPrepSourceResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
            }
        } catch (_: OutOfMemoryError) {
            PhotoPrepSourceResult.Refused(PhotoPrepFailure.TOO_LARGE)
        } catch (_: Exception) {
            PhotoPrepSourceResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
        }
    }

    /** Delete one photo on this phone only, after asking (section 7, full screen). [done] runs on the main thread. */
    fun confirmDelete(activity: Activity, node: PhotoNode, itemId: String, done: (Boolean) -> Unit) {
        AlertDialog.Builder(activity)
            .setTitle(R.string.photo_delete_ask_title)
            .setMessage(R.string.photo_delete_ask_body)
            .setNegativeButton(R.string.photo_cancel, null)
            .setPositiveButton(R.string.photo_delete) { _, _ ->
                worker.execute {
                    val ok = try { node.deletePhoto(itemId) } catch (_: Exception) { false }
                    if (ok) PhotoBitmaps.evict(itemId)
                    activity.runOnUiThread { done(ok) }
                }
            }
            .show()
    }

    /**
     * Save the re-encoded JPEG to the gallery (section 7). API 29+: MediaStore `Pictures/Pathweft`, no permission,
     * written on a background thread. 26–28: the caller starts [createDocumentIntent] and hands the chosen place to
     * [saveTo]; this function returns false then so the caller knows to ask.
     */
    fun saveToGallery(activity: Activity, jpeg: ByteArray): Boolean {
        if (HostilePhoto.check(jpeg) == null) { // only checked bytes are written (point 11)
            Toast.makeText(activity, R.string.photo_could_not_save, Toast.LENGTH_LONG).show()
            return true
        }
        if (PhotoModel.saveRoute(Build.VERSION.SDK_INT) != PhotoModel.SaveRoute.MEDIA_STORE) return false
        worker.execute {
            val saved = saveToMediaStore(activity, jpeg)
            activity.runOnUiThread {
                if (!activity.isFinishing && !activity.isDestroyed) {
                    Toast.makeText(
                        activity,
                        if (saved) activity.getString(R.string.photo_saved_to_gallery) else activity.getString(R.string.photo_could_not_save),
                        Toast.LENGTH_LONG,
                    ).show()
                }
            }
        }
        return true
    }

    fun createDocumentIntent(): Intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
        type = "image/jpeg"
        addCategory(Intent.CATEGORY_OPENABLE)
        putExtra(Intent.EXTRA_TITLE, "pathweft-photo.jpg")
    }

    /**
     * Write [jpeg] to the place the person picked (API 26–28 route), only when it passed the received-image
     * check (point 11). On a background thread.
     */
    fun saveTo(activity: Activity, uri: Uri, jpeg: ByteArray): Boolean {
        if (HostilePhoto.check(jpeg) == null) return false
        return try {
            activity.contentResolver.openOutputStream(uri, "wt")?.use { out -> out.write(jpeg); true } ?: false
        } catch (_: Exception) {
            false
        }
    }

    private fun saveToMediaStore(activity: Activity, jpeg: ByteArray): Boolean {
        return try {
            val values = ContentValues().apply {
                put(Images.Media.DISPLAY_NAME, "pathweft-photo.jpg")
                put(Images.Media.MIME_TYPE, "image/jpeg")
                put(Images.Media.RELATIVE_PATH, "Pictures/Pathweft")
                put(Images.Media.IS_PENDING, 1)
            }
            val uri = activity.contentResolver.insert(Images.Media.EXTERNAL_CONTENT_URI, values) ?: return false
            try {
                activity.contentResolver.openOutputStream(uri)?.use { out -> out.write(jpeg) } ?: return false
                values.clear()
                values.put(Images.Media.IS_PENDING, 0)
                activity.contentResolver.update(uri, values, null, null)
                true
            } catch (_: Exception) {
                try { activity.contentResolver.delete(uri, null, null) } catch (_: Exception) { }
                false
            }
        } catch (_: Exception) {
            false
        }
    }
}

