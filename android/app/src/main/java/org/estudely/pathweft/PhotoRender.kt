package org.estudely.pathweft

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Matrix
import android.graphics.Paint
import kotlin.math.min

/*
 * Draws the model's transform onto a bitmap, off the main thread. One canvas pass applies the 90-degree turns and
 * the crop together; [renderPreviewFull] makes the full turned picture for the crop tool. Every failure, including
 * OutOfMemoryError, returns null and the caller shows the existing "too large" words.
 */
internal object PhotoRender {
    private val paint = Paint(Paint.FILTER_BITMAP_FLAG or Paint.ANTI_ALIAS_FLAG)

    fun render(
        source: Bitmap, state: PhotoEditState, scale: Double = 1.0, opRenderer: PhotoOpRenderer? = null,
    ): Bitmap? {
        if (source.isRecycled) return null
        return try {
            val spec = PhotoRenderPlan.of(source.width, source.height, state, scale)
            val out = Bitmap.createBitmap(spec.outWidth, spec.outHeight, Bitmap.Config.ARGB_8888)
            val matrix = Matrix()
            matrix.setValues(
                floatArrayOf(
                    spec.values[0].toFloat(), spec.values[1].toFloat(), spec.values[2].toFloat(),
                    spec.values[3].toFloat(), spec.values[4].toFloat(), spec.values[5].toFloat(),
                    0f, 0f, 1f,
                ),
            )
            val canvas = Canvas(out)
            canvas.drawBitmap(source, matrix, paint)
            if (opRenderer != null && state.ops.isNotEmpty()) {
                // The same map burns the operations into output pixels; hide rounds outward to whole pixels.
                opRenderer.draw(canvas, state.ops, source.width, source.height, spec.values)
            }
            out
        } catch (_: OutOfMemoryError) {
            null
        } catch (_: Exception) {
            null
        }
    }

    /** The whole oriented picture (turns, mirror, straighten; no crop), scaled for the crop tool. */
    fun renderPreviewFull(source: Bitmap, transform: PhotoTransform, targetLongSide: Int): Bitmap? {
        if (source.isRecycled) return null
        val longSide = maxOf(source.width, source.height).toDouble()
        val scale = if (longSide > 0.0) min(1.0, targetLongSide / longSide) else 1.0
        val full = transform.copy(
            turns = transform.normalizedTurns, crop = null, straighten = transform.normalizedStraighten,
        )
        return render(source, PhotoEditState(full), scale)
    }
}
