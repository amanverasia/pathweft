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
import android.view.View
import android.widget.Button
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Toast
import java.util.concurrent.Executors

/*
 * Picking a photo, showing it before it is sent, saving one to the gallery and deleting one (design sections 4.5,
 * 5 and 7). The picker needs no storage permission on any version. Reading, EXIF and re-encoding, and saving all
 * run on a background thread; the main thread only draws. Nothing is written to shared storage except by Save to
 * gallery, and no file name or image content is logged.
 */

internal object PhotoFlow {
    const val REQUEST_PICK = 0x5068 // "Ph"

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

    /** A picker answer: prepare the photo off the main thread, then show the preview. True when it was ours. */
    fun onPickResult(
        activity: Activity, requestCode: Int, resultCode: Int, data: Intent?,
        peerName: String, nearby: Boolean, onSend: (PreparedPhoto) -> Unit,
    ): Boolean {
        if (requestCode != REQUEST_PICK) return false
        if (resultCode != Activity.RESULT_OK) return true
        val uri = data?.data ?: data?.clipData?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.uri ?: return true
        val texts = ResourcePhotoTexts(activity.resources)
        worker.execute {
            val result = prepareFrom(activity, uri)
            activity.runOnUiThread {
                if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                when (result) {
                    is PhotoPrepResult.Ready -> showPreview(activity, result.photo, peerName, nearby, texts, onSend)
                    is PhotoPrepResult.Refused -> Toast.makeText(
                        activity, PhotoModel.failureText(result.failure, texts), Toast.LENGTH_LONG,
                    ).show()
                }
            }
        }
        return true
    }

    private fun prepareFrom(activity: Activity, uri: Uri): PhotoPrepResult {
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
                    if (total > PhotoLimits.PICK_MAX_BYTES) return PhotoPrepResult.Refused(PhotoPrepFailure.TOO_LARGE)
                    out.write(buffer, 0, read)
                }
                out.toByteArray()
            } ?: return PhotoPrepResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
            PhotoPrep.prepare(bytes, orientation)
        } catch (_: OutOfMemoryError) {
            PhotoPrepResult.Refused(PhotoPrepFailure.TOO_LARGE)
        } catch (_: Exception) {
            PhotoPrepResult.Refused(PhotoPrepFailure.NOT_A_PHOTO)
        }
    }

    /** Before sending (section 7): the shrunk photo, its size in plain words, Send and Cancel. */
    fun showPreview(
        activity: Activity, prepared: PreparedPhoto, peerName: String, nearby: Boolean,
        texts: PhotoTexts, onSend: (PreparedPhoto) -> Unit,
    ) {
        val look = Look(activity)
        val column = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(look.px(20f), look.px(16f), look.px(20f), look.px(16f))
        }
        val image = ImageView(activity).apply {
            id = R.id.photo_preview_image
            scaleType = ImageView.ScaleType.FIT_CENTER
            adjustViewBounds = true
            setBackgroundColor(look.tint)
        }
        column.addView(image, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        val details = look.label(15f, look.soft).apply {
            id = R.id.photo_preview_details
            text = PhotoModel.previewDetails(prepared.photoBytes.size, texts)
            setPadding(0, look.px(10f), 0, 0)
        }
        column.addView(details)
        if (!nearby) {
            val waits = look.label(15f, look.wait).apply {
                text = PhotoModel.previewWaitsNear(peerName, texts)
                setPadding(0, look.px(6f), 0, 0)
            }
            column.addView(waits)
        }
        val buttons = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(0, look.px(12f), 0, 0)
        }
        val cancel = Button(activity).apply {
            id = R.id.photo_preview_cancel
            setText(R.string.photo_cancel)
            isAllCaps = false
            minimumHeight = look.px(48f)
        }
        val send = Button(activity).apply {
            id = R.id.photo_preview_send
            setText(R.string.photo_send)
            isAllCaps = false
            minimumHeight = look.px(48f)
        }
        buttons.addView(cancel, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        buttons.addView(send, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = look.px(10f) })
        column.addView(buttons)
        val dialog = AlertDialog.Builder(activity)
            .setView(ScrollView(activity).apply { addView(column) })
            .create()
        send.setOnClickListener {
            dialog.dismiss()
            onSend(prepared)
        }
        cancel.setOnClickListener { dialog.dismiss() }
        dialog.show()
        // Show the prepared JPEG itself (already re-encoded, metadata-free), sampled to the screen. Off the main thread.
        PhotoBitmaps.decodeUncached(decode = {
            PhotoPrep.decodeReceived(prepared.photoBytes, activity.resources.displayMetrics.widthPixels)
        }) { bitmap ->
            if (bitmap != null && dialog.isShowing) image.setImageBitmap(bitmap)
            else if (bitmap == null && dialog.isShowing) {
                image.visibility = View.GONE
                details.text = texts.text(PhotoMsg.CANNOT_SHOW)
            }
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

