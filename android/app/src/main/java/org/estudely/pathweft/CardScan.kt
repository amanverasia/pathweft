package org.estudely.pathweft

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.widget.Toast

/** Scanning a card with the camera, for the screens that add a contact, a feed or a mailbox. */
internal class CardScan(private val activity: Activity) {
    /** The card kind a pending camera-permission request will scan for. */
    private var kind = ScannerActivity.KIND_CONTACT

    fun scan(kind: String) {
        this.kind = kind
        if (activity.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            @Suppress("DEPRECATION") activity.startActivityForResult(
                Intent(activity, ScannerActivity::class.java).putExtra(ScannerActivity.EXTRA_KIND, kind), SCAN_REQUEST)
        } else activity.requestPermissions(arrayOf(Manifest.permission.CAMERA), CAMERA_REQUEST)
    }

    /** Call from onActivityResult: [found] gets the kind and the text of a scanned card. */
    fun onActivityResult(code: Int, resultCode: Int, data: Intent?, found: (kind: String?, card: String) -> Unit) {
        val card = data?.getStringExtra(ScannerActivity.EXTRA_CARD)
        if (code == SCAN_REQUEST && resultCode == Activity.RESULT_OK && card != null) {
            found(data.getStringExtra(ScannerActivity.EXTRA_KIND), card)
        }
    }

    /** Call from onRequestPermissionsResult. True when the answer was about the camera. */
    fun onPermissionResult(code: Int, results: IntArray): Boolean {
        if (code != CAMERA_REQUEST) return false
        when {
            results.firstOrNull() == PackageManager.PERMISSION_GRANTED -> scan(kind)
            results.isNotEmpty() ->
                Toast.makeText(activity, when (kind) {
                    ScannerActivity.KIND_PERSON -> activity.getString(R.string.add_person_camera)
                    ScannerActivity.KIND_INTERNET_INVITE -> activity.getString(R.string.internet_camera)
                    ScannerActivity.KIND_FEED -> "Camera access is needed only to scan a feed's QR code. You can paste its card instead."
                    ScannerActivity.KIND_MAILBOX_INVITE -> "Camera access is needed only to scan a mailbox invite QR code. You can paste the invite card instead."
                    else -> "Camera access is needed only to scan a contact's QR code. You can paste their card instead."
                }, Toast.LENGTH_LONG).show()
        }
        return true
    }

    private companion object {
        const val CAMERA_REQUEST = 43
        const val SCAN_REQUEST = 50
    }
}
