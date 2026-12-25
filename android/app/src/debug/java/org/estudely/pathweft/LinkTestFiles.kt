package org.estudely.pathweft

import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import java.io.File
import java.io.FileNotFoundException

/** Hands the link test's result files to the app that the person picks in Android's share sheet, read only. */
class LinkTestFiles : ContentProvider() {
    companion object {
        const val FOLDER = "link-test"
        private val NAME = Regex("pathweft-link-test-[0-9]+\\.json")

        /** One file per run, the oldest first. They stay until the app is removed or Android clears its cache. */
        fun results(cache: File): List<File> = File(cache, FOLDER).listFiles().orEmpty()
            .filter { NAME.matches(it.name) }.sortedBy { it.lastModified() }

        fun uri(packageName: String, file: File): Uri =
            Uri.Builder().scheme("content").authority("$packageName.results").appendPath(file.name).build()
    }

    private fun file(uri: Uri): File {
        val name = uri.lastPathSegment.orEmpty()
        val file = File(File(context!!.cacheDir, FOLDER), name)
        if (!NAME.matches(name) || !file.isFile) throw FileNotFoundException("no such result")
        return file
    }

    override fun onCreate() = true
    override fun getType(uri: Uri) = "application/json"
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") throw FileNotFoundException("read only")
        return ParcelFileDescriptor.open(file(uri), ParcelFileDescriptor.MODE_READ_ONLY)
    }

    override fun query(uri: Uri, projection: Array<String>?, selection: String?, args: Array<String>?, order: String?): Cursor {
        val file = file(uri)
        val columns = projection ?: arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
        return MatrixCursor(columns).apply {
            addRow(columns.map {
                when (it) {
                    OpenableColumns.DISPLAY_NAME -> file.name
                    OpenableColumns.SIZE -> file.length()
                    else -> null
                }
            }.toTypedArray<Any?>())
        }
    }

    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, args: Array<String>?) = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, args: Array<String>?) = 0
}
