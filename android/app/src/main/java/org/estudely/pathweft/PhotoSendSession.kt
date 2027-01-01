package org.estudely.pathweft

import android.graphics.Bitmap
import android.graphics.Typeface
import android.os.Handler
import android.os.Looper
import java.util.concurrent.Executors

/*
 * The picked photo's page state while the full-screen edit page is open. The source bitmap stays in this process
 * only, never in an Intent or a saved-state bundle and never written to disk; if the process is killed the page
 * finds no session and closes quietly. The source bitmap is touched only by the single edit thread and is recycled
 * when the page closes.
 *
 * Two rendered copies are kept: [basePrepared] (transform only, shown under the on-screen operation overlay) and
 * [prepared] (transform and all operations, drawn on the full-size bitmap and encoded through PhotoPrep for the size
 * and for Send). Every committed step goes into [PhotoHistory] so Undo and Reset cover all edits.
 */
internal class PhotoSendSession(
    val token: String,
    val source: Bitmap,
    val initial: PreparedPhoto,
    val peerName: String,
    val nearby: Boolean,
    typeface: Typeface,
    val internetNet: PhotoModel.PhotoNet = PhotoModel.PhotoNet.WAITING,
) {
    val sourceW: Int get() = source.width
    val sourceH: Int get() = source.height

    private val main = Handler(Looper.getMainLooper())
    private val lock = Any()
    private val opRenderer = PhotoOpRenderer(typeface)

    /** Main-thread state; guarded by [lock] alongside history. */
    private var history = PhotoHistory()
    /** The last history whose photo encoded cleanly; a failed encode goes back to it. */
    private var goodHistory = PhotoHistory()

    @Volatile var state: PhotoEditState = PhotoEditState(); private set
    @Volatile var prepared: PreparedPhoto = initial; private set
    @Volatile var preparedState: PhotoEditState = PhotoEditState(); private set
    @Volatile var basePrepared: PreparedPhoto = initial; private set
    @Volatile var baseTransform: PhotoTransform = PhotoTransform(); private set
    @Volatile var preparing: Boolean = false; private set
    @Volatile var lastFailure: PhotoPrepFailure? = null; private set
    @Volatile private var released = false
    private var generation = 0
    private var previewGeneration = 0

    // Worker-side truth for the base copy, guarded by [lock].
    private var basePreparedW: PreparedPhoto = initial
    private var baseTransformW: PhotoTransform = PhotoTransform()

    /** Called on the main thread after state, prepared, preparing or undo availability changes. */
    var listener: (() -> Unit)? = null

    val canUndo: Boolean get() = synchronized(lock) { !released && history.canUndo }

    fun clearFailure() { lastFailure = null }

    private fun canonical(transform: PhotoTransform) = PhotoTransform(
        transform.normalizedTurns, transform.crop, transform.mirror, transform.normalizedStraighten,
    )

    /** Main thread: one undoable step (rotate, crop done, a new operation, a text change). */
    fun commit(newState: PhotoEditState) {
        updateHistory { it.commit(newState) }
    }

    fun undo() {
        updateHistory { it.undo() }
    }

    fun resetEdits() {
        updateHistory { it.reset() }
    }

    private fun updateHistory(change: (PhotoHistory) -> PhotoHistory) {
        var wanted: PhotoEditState? = null
        var token = 0
        var fast = false
        synchronized(lock) {
            if (released) return
            val nextHistory = change(history)
            if (nextHistory == history) return
            history = nextHistory
            state = nextHistory.current
            generation++
            token = generation
            if (state.ops.isEmpty() && canonical(state.transform) == baseTransformW) {
                prepared = basePreparedW
                preparedState = state
                basePrepared = basePreparedW
                baseTransform = baseTransformW
                preparing = false
                goodHistory = nextHistory
                fast = true
            } else {
                preparing = true
                wanted = state
            }
        }
        listener?.invoke()
        if (fast) return
        val snapshot = wanted ?: return
        executor.execute { runEncode(snapshot, token) }
    }

    private fun runEncode(wanted: PhotoEditState, token: Int) {
        val oldBaseTransform: PhotoTransform
        val cachedBase: PreparedPhoto
        synchronized(lock) {
            if (released || token != generation) return
            oldBaseTransform = baseTransformW
            cachedBase = basePreparedW
        }
        val wantedTransform = canonical(wanted.transform)
        val wantBase = wantedTransform != oldBaseTransform
        var newBase: PreparedPhoto = cachedBase
        var newBaseTransform: PhotoTransform = oldBaseTransform
        if (wantBase) {
            val baseResult: PhotoPrepResult = if (
                wantedTransform.turns == 0 && wantedTransform.crop == null &&
                !wantedTransform.mirror && wantedTransform.straighten == 0.0
            ) {
                PhotoPrepResult.Ready(initial)
            } else {
                renderAndEncode(PhotoEditState(wantedTransform, emptyList()))
            }
            if (baseResult is PhotoPrepResult.Refused) {
                publishFailure(baseResult.failure, token)
                return
            }
            newBase = (baseResult as PhotoPrepResult.Ready).photo
            newBaseTransform = wantedTransform
        }
        val finalResult: PhotoPrepResult = when {
            wanted.ops.isEmpty() && !wantBase -> PhotoPrepResult.Ready(cachedBase)
            wanted.ops.isEmpty() -> PhotoPrepResult.Ready(newBase)
            else -> renderAndEncode(wanted)
        }
        if (finalResult is PhotoPrepResult.Refused) {
            publishFailure(finalResult.failure, token)
            return
        }
        val newFinal = (finalResult as PhotoPrepResult.Ready).photo
        synchronized(lock) {
            if (released || token != generation) return
            basePreparedW = newBase
            baseTransformW = newBaseTransform
        }
        main.post {
            var notify = false
            synchronized(lock) {
                if (!released && token == generation) {
                    basePrepared = newBase
                    baseTransform = newBaseTransform
                    prepared = newFinal
                    preparedState = wanted
                    goodHistory = history
                    lastFailure = null
                    preparing = false
                    notify = true
                }
            }
            if (notify) listener?.invoke()
        }
    }

    private fun renderAndEncode(snapshot: PhotoEditState): PhotoPrepResult {
        val rendered = PhotoRender.render(source, snapshot, 1.0, opRenderer)
            ?: return PhotoPrepResult.Refused(PhotoPrepFailure.TOO_LARGE)
        return try {
            PhotoPrep.encodeBitmap(rendered)
        } finally {
            rendered.recycle()
        }
    }

    private fun publishFailure(failure: PhotoPrepFailure, token: Int) {
        main.post {
            var notify = false
            synchronized(lock) {
                if (!released && token == generation) {
                    lastFailure = failure
                    preparing = false
                    // A failed edit is not kept: go back to the last photo that encoded cleanly, and drop the
                    // failed step from the undo history too.
                    history = goodHistory
                    state = goodHistory.current
                    notify = true
                }
            }
            if (notify) listener?.invoke()
        }
    }

    /** The whole oriented picture for the crop tool, scaled to the screen; delivered on the main thread. */
    fun fullPreview(transform: PhotoTransform, targetLongSide: Int, deliver: (Bitmap?) -> Unit) {
        val token: Int
        synchronized(lock) {
            if (released) {
                deliver(null)
                return
            }
            previewGeneration++
            token = previewGeneration
        }
        executor.execute {
            // A fast slider drag queues several previews; drop the old ones before spending time rendering them.
            val stale = synchronized(lock) { released || token != previewGeneration }
            if (stale) return@execute
            val bitmap = PhotoRender.renderPreviewFull(source, transform, targetLongSide)
            main.post {
                val active: Boolean
                synchronized(lock) { active = !released && token == previewGeneration }
                if (active) deliver(bitmap) else bitmap?.recycle()
            }
        }
    }

    /** Stop the page: the source bitmap is recycled on the edit thread after any work already queued. */
    fun release() {
        synchronized(lock) {
            if (released) return
            released = true
            generation++
            previewGeneration++
        }
        listener = null
        executor.execute {
            if (!source.isRecycled) source.recycle()
        }
    }

    companion object {
        private val executor = Executors.newSingleThreadExecutor { task ->
            Thread(task, "photo-send-edit").apply { isDaemon = true }
        }
    }
}

/** One finished send page: the prepared photo and its optional cleaned caption (one item with the photo). */
internal data class PhotoSendResult(val photo: PreparedPhoto, val caption: String)

/**
 * The one open send page's session and its finished result (in process memory only). Keyed by a random token that
 * travels in the Intent in place of any image bytes. A missing token after process death means quiet close.
 */
internal object PhotoSendHolder {
    private var session: PhotoSendSession? = null
    private var resultToken: String? = null
    private var result: PhotoSendResult? = null

    @Synchronized fun install(newSession: PhotoSendSession) {
        session?.release()
        session = newSession
        resultToken = null
        result = null
    }

    @Synchronized fun session(token: String): PhotoSendSession? = session?.takeIf { it.token == token }

    @Synchronized fun complete(token: String, photo: PreparedPhoto, caption: String) {
        val current = session ?: return
        if (current.token != token) return
        current.release()
        session = null
        resultToken = token
        result = PhotoSendResult(photo, caption)
    }

    @Synchronized fun cancel(token: String) {
        val current = session ?: return
        if (current.token != token) return
        current.release()
        session = null
    }

    @Synchronized fun takeResult(token: String?): PhotoSendResult? {
        if (token == null || token != resultToken) return null
        val finished = result
        result = null
        resultToken = null
        return finished
    }
}
