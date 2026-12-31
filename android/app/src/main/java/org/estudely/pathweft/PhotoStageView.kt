@file:android.annotation.SuppressLint("ViewConstructor")

package org.estudely.pathweft

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.RectF
import android.os.Build
import android.view.MotionEvent
import android.view.View
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min

/** The page tools used with the photo: none, pen, shapes, hide brush, hide box, or moving/sizing selected text. */
internal enum class PhotoTool { NONE, PEN, SHAPES, HIDE_PAINT, HIDE_BOX, TEXT }

/*
 * The dark photo area of the send page: the whole picture fitted inside the free space, never cropped and never
 * scrolling, the crop frame over it with corner/edge/frame drags, and the operation list drawn from the same pure
 * geometry and renderer used for the full-size bitmap at Send. All limits live in PhotoGeometry.
 */
internal class PhotoStageView(context: Context) : View(context) {
    var bitmap: Bitmap? = null
        set(value) {
            if (field !== value) {
                field = value
                invalidate()
            }
        }

    /** The logical photo size the bitmap shows, so a sampled display copy maps to photo coordinates. */
    var photoW: Double = 0.0
        set(value) { field = value; invalidate() }
    var photoH: Double = 0.0
        set(value) { field = value; invalidate() }

    var cropMode = false
        set(value) {
            field = value
            if (!value) activeHandle = CropHandle.NONE
            updateGestureExclusions()
            invalidate()
        }
    var cropRect: PhotoRect? = null
        set(value) { field = value; updateGestureExclusions(); invalidate() }
    var cropBounds: PhotoRect = PhotoRect(0.0, 0.0, 0.0, 0.0)
    var aspect: PhotoAspect = PhotoAspect.FREE
    var minCropSide: Double = 0.0
    var onCropChanged: ((PhotoRect) -> Unit)? = null

    var sourceW: Int = 0
    var sourceH: Int = 0
    var transform: PhotoTransform = PhotoTransform()
    var ops: List<PhotoOp> = emptyList()
        set(value) { field = value; invalidate() }
    var tool: PhotoTool = PhotoTool.NONE
        set(value) {
            if (field != value) {
                field = value
                clearGesture()
                invalidate()
            }
        }
    var drawColor: PhotoInk = PhotoInk.RED
        set(value) { field = value }
    var drawWidth: PhotoStrokeWidth = PhotoStrokeWidth.THICK
        set(value) { field = value }
    var shapeKind: PhotoShape = PhotoShape.ARROW
        set(value) { field = value }
    /** Strong grid over the whole picture while the straighten slider is being dragged. */
    var straightenGuide: Boolean = false
        set(value) { if (field != value) { field = value; invalidate() } }
    var selectedText: Int? = null
        set(value) { field = value; invalidate() }
    var textPreview: PhotoOp.Text? = null
        set(value) { field = value; invalidate() }
    var opRenderer: PhotoOpRenderer? = null
    var onOpCommitted: ((PhotoOp) -> Unit)? = null
    var onTextCommitted: ((PhotoOp.Text) -> Unit)? = null
    var onTextPicked: ((Int) -> Unit)? = null

    private val density = resources.displayMetrics.density
    private val drawRect = RectF()
    private val bitmapPaint = Paint(Paint.FILTER_BITMAP_FLAG or Paint.ANTI_ALIAS_FLAG)
    private val dimPaint = Paint().apply { color = context.getColor(R.color.photo_crop_dim) }
    private val framePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        color = context.getColor(R.color.photo_crop_line)
        strokeWidth = 2f * density
    }
    private val gridPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        color = context.getColor(R.color.photo_crop_line)
        alpha = 130
        strokeWidth = 1f * density
    }
    private val handlePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        color = context.getColor(R.color.photo_crop_line)
        strokeWidth = 4f * density
        strokeCap = Paint.Cap.SQUARE
    }
    private val selectPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        color = context.getColor(R.color.photo_crop_line)
    }
    private val selectionRect = RectF()

    private var activeHandle = CropHandle.NONE
    private var startRect: PhotoRect? = null
    private var startPoint = PhotoPoint(0.0, 0.0)
    private var lastExclusions: List<Rect> = emptyList()

    // Page-tool gesture state.
    private var draftOp: PhotoOp? = null
    private val strokePoints = mutableListOf<PhotoPoint>()
    private var boxStart: PhotoPoint? = null
    private var shapeStart: PhotoPoint? = null
    private var shapeStartOut: PhotoPoint? = null
    private var lastViewX = 0f
    private var lastViewY = 0f
    private var textGestureStart: PhotoOp.Text? = null
    private var pinchActive = false
    private var pinchStartDist = 0.0
    private var pinchStartText: PhotoOp.Text? = null

    private fun fitRect(): PhotoRect {
        val padL = paddingLeft.toDouble()
        val padT = paddingTop.toDouble()
        val w = (width - paddingLeft - paddingRight).toDouble()
        val h = (height - paddingTop - paddingBottom).toDouble()
        val fit = PhotoGeometry.fit(photoW, photoH, w, h)
        return PhotoRect(fit.left + padL, fit.top + padT, fit.right + padL, fit.bottom + padT)
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        updateGestureExclusions()
    }

    private fun updateGestureExclusions() {
        if (Build.VERSION.SDK_INT < 29) return
        val rects = mutableListOf<Rect>()
        val rect = cropRect
        if (cropMode && rect != null && photoW > 0.0 && photoH > 0.0 && width > 0 && height > 0) {
            val fit = fitRect()
            if (fit.width > 0.0 && fit.height > 0.0) {
                val half = (28f * density).toInt()
                val points = listOf(
                    rect.left to rect.top, rect.right to rect.top,
                    rect.left to rect.bottom, rect.right to rect.bottom,
                    rect.centerX to rect.top, rect.centerX to rect.bottom,
                    rect.left to rect.centerY, rect.right to rect.centerY,
                )
                for ((px, py) in points) {
                    val v = PhotoGeometry.photoToView(px, py, fit, photoW, photoH)
                    val x = v.x.toInt()
                    val y = v.y.toInt()
                    val r = Rect(
                        (x - half).coerceIn(0, width), (y - half).coerceIn(0, height),
                        (x + half).coerceIn(0, width), (y + half).coerceIn(0, height),
                    )
                    if (!r.isEmpty) rects += r
                }
            }
        }
        if (rects != lastExclusions) {
            lastExclusions = rects
            systemGestureExclusionRects = rects
        }
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        val fit = fitRect()
        if (fit.width <= 0.0 || fit.height <= 0.0) return
        val bmp = bitmap
        if (bmp != null && !bmp.isRecycled) {
            drawRect.set(fit.left.toFloat(), fit.top.toFloat(), fit.right.toFloat(), fit.bottom.toFloat())
            canvas.drawBitmap(bmp, null, drawRect, bitmapPaint)
        }
        drawOperations(canvas, fit)
        if (cropMode) {
            val rect = cropRect
            if (rect != null) drawCrop(canvas, fit, rect)
            if (straightenGuide) drawStraightenGrid(canvas, fit)
        }
    }

    private fun drawStraightenGrid(canvas: Canvas, fit: PhotoRect) {
        val l = fit.left.toFloat(); val t = fit.top.toFloat()
        val r = fit.right.toFloat(); val b = fit.bottom.toFloat()
        gridPaint.alpha = 210
        for (i in 1..2) {
            val x = l + (r - l) * i / 3f
            val y = t + (b - t) * i / 3f
            canvas.drawLine(x, t, x, b, gridPaint)
            canvas.drawLine(l, y, r, y, gridPaint)
        }
        gridPaint.alpha = 130
    }

    private fun drawOperations(canvas: Canvas, fit: PhotoRect) {
        val renderer = opRenderer ?: return
        if (sourceW <= 0 || sourceH <= 0 || photoW <= 0.0 || photoH <= 0.0) return
        val draft = draftOp
        val preview = textPreview
        if (ops.isEmpty() && draft == null && preview == null && selectedText == null) return
        val values = PhotoGeometry.sourceToViewMatrix(sourceW, sourceH, transform, photoW, photoH, fit)
        val selected = selectedText
        // Operations are clipped to the picture itself on screen just as they are clipped by the output bitmap
        // when sent, so a crop never leaves marks hanging outside the photo.
        canvas.save()
        canvas.clipRect(fit.left.toFloat(), fit.top.toFloat(), fit.right.toFloat(), fit.bottom.toFloat())
        for (i in ops.indices) {
            val op = if (i == selected && preview != null) preview else ops[i]
            renderer.drawOp(canvas, op, sourceW, sourceH, values)
        }
        if (draft != null) renderer.drawOp(canvas, draft, sourceW, sourceH, values)
        if (selected != null && selected in ops.indices) {
            val text = preview ?: ops[selected] as? PhotoOp.Text
            if (text != null) {
                val scale = hypot(values[0], values[3])
                val pad = max(2.0, text.size * 0.12)
                val w = (renderer.measureWidth(text.text, text.size) + pad * 2) * scale
                val h = (renderer.lineHeight(text.size) + pad * 2) * scale
                val anchor = PhotoPoint(
                    values[0] * text.at.x + values[1] * text.at.y + values[2],
                    values[3] * text.at.x + values[4] * text.at.y + values[5],
                )
                selectionRect.set(
                    (anchor.x - w / 2.0).toFloat(), (anchor.y - h / 2.0).toFloat(),
                    (anchor.x + w / 2.0).toFloat(), (anchor.y + h / 2.0).toFloat(),
                )
                selectPaint.strokeWidth = 2f * density
                canvas.drawRect(selectionRect, selectPaint)
            }
        }
        canvas.restore()
    }

    private fun drawCrop(canvas: Canvas, fit: PhotoRect, rect: PhotoRect) {
        val photoW = photoW
        val photoH = photoH
        if (photoW <= 0.0 || photoH <= 0.0) return
        fun vx(x: Double) = PhotoGeometry.photoToView(x, 0.0, fit, photoW, photoH).x.toFloat()
        fun vy(y: Double) = PhotoGeometry.photoToView(0.0, y, fit, photoW, photoH).y.toFloat()
        val left = vx(rect.left)
        val top = vy(rect.top)
        val right = vx(rect.right)
        val bottom = vy(rect.bottom)
        val fitL = fit.left.toFloat(); val fitT = fit.top.toFloat()
        val fitR = fit.right.toFloat(); val fitB = fit.bottom.toFloat()
        canvas.drawRect(fitL, fitT, fitR, top, dimPaint)
        canvas.drawRect(fitL, bottom, fitR, fitB, dimPaint)
        canvas.drawRect(fitL, top, left, bottom, dimPaint)
        canvas.drawRect(right, top, fitR, bottom, dimPaint)
        canvas.drawRect(left, top, right, bottom, framePaint)
        val thirdW = (right - left) / 3f
        val thirdH = (bottom - top) / 3f
        canvas.drawLine(left + thirdW, top, left + thirdW, bottom, gridPaint)
        canvas.drawLine(left + 2 * thirdW, top, left + 2 * thirdW, bottom, gridPaint)
        canvas.drawLine(left, top + thirdH, right, top + thirdH, gridPaint)
        canvas.drawLine(left, top + 2 * thirdH, right, top + 2 * thirdH, gridPaint)
        val corner = 18f * density
        val edge = 14f * density
        canvas.drawLine(left, top, left + corner, top, handlePaint)
        canvas.drawLine(left, top, left, top + corner, handlePaint)
        canvas.drawLine(right, top, right - corner, top, handlePaint)
        canvas.drawLine(right, top, right, top + corner, handlePaint)
        canvas.drawLine(left, bottom, left + corner, bottom, handlePaint)
        canvas.drawLine(left, bottom, left, bottom - corner, handlePaint)
        canvas.drawLine(right, bottom, right - corner, bottom, handlePaint)
        canvas.drawLine(right, bottom, right, bottom - corner, handlePaint)
        val midX = (left + right) / 2f
        val midY = (top + bottom) / 2f
        canvas.drawLine(midX - edge, top, midX + edge, top, handlePaint)
        canvas.drawLine(midX - edge, bottom, midX + edge, bottom, handlePaint)
        canvas.drawLine(left, midY - edge, left, midY + edge, handlePaint)
        canvas.drawLine(right, midY - edge, right, midY + edge, handlePaint)
    }

    private fun clearGesture() {
        draftOp = null
        strokePoints.clear()
        boxStart = null
        shapeStart = null
        shapeStartOut = null
        textGestureStart = null
        pinchActive = false
        pinchStartText = null
        textPreview = null
    }

    private fun pointSource(x: Float, y: Float, clampToPhoto: Boolean): PhotoPoint? {
        if (sourceW <= 0 || sourceH <= 0 || photoW <= 0.0 || photoH <= 0.0) return null
        val fit = fitRect()
        if (fit.width <= 0.0 || fit.height <= 0.0) return null
        return PhotoGeometry.viewToSource(
            x.toDouble(), y.toDouble(), fit, photoW, photoH, transform, sourceW, sourceH, clampToPhoto,
        )
    }

    /** A touch point in output pixels (what the person sees), clamped to the picture when asked. */
    private fun pointOutput(x: Float, y: Float, clampToPhoto: Boolean): PhotoPoint? {
        if (sourceW <= 0 || sourceH <= 0 || photoW <= 0.0 || photoH <= 0.0) return null
        val fit = fitRect()
        if (fit.width <= 0.0 || fit.height <= 0.0) return null
        return PhotoGeometry.viewToOutput(
            x.toDouble(), y.toDouble(), fit, photoW, photoH, clampToPhoto,
        )
    }

    private fun selectedTextOp(): PhotoOp.Text? {
        val index = selectedText ?: return null
        return ops.getOrNull(index) as? PhotoOp.Text
    }

    private fun clampText(text: PhotoOp.Text): PhotoPoint {
        val renderer = opRenderer ?: return PhotoGeometry.clampTextAnchor(text.at, sourceW, sourceH, transform)
        val pad = max(2.0, text.size * 0.12)
        val halfW = renderer.measureWidth(text.text, text.size) / 2.0 + pad
        val halfH = renderer.lineHeight(text.size) / 2.0 + pad
        return PhotoGeometry.clampTextBox(text.at, halfW, halfH, sourceW, sourceH, transform)
    }

    private fun textIndexAt(viewX: Float, viewY: Float): Int? {
        val renderer = opRenderer ?: return null
        val point = pointSource(viewX, viewY, clampToPhoto = false) ?: return null
        val fit = fitRect()
        if (fit.width <= 0.0) return null
        val slack = 12.0 * density * (if (photoW > 0.0) photoW / fit.width else 1.0)
        for (i in ops.indices.reversed()) {
            val text = ops[i] as? PhotoOp.Text ?: continue
            val pad = max(2.0, text.size * 0.12) + slack
            val halfW = renderer.measureWidth(text.text, text.size) / 2.0 + pad
            val halfH = renderer.lineHeight(text.size) / 2.0 + pad
            if (kotlin.math.abs(point.x - text.at.x) <= halfW &&
                kotlin.math.abs(point.y - text.at.y) <= halfH
            ) return i
        }
        return null
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (cropMode) return onCropTouch(event)
        if (tool == PhotoTool.NONE) return false
        when (tool) {
            PhotoTool.TEXT -> return onTextTouch(event)
            PhotoTool.PEN, PhotoTool.SHAPES, PhotoTool.HIDE_PAINT, PhotoTool.HIDE_BOX -> return onDrawTouch(event)
            else -> return false
        }
    }

    private fun onDrawTouch(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                if (tool == PhotoTool.HIDE_BOX) {
                    val point = pointOutput(event.x, event.y, clampToPhoto = true) ?: return false
                    parent?.requestDisallowInterceptTouchEvent(true)
                    boxStart = point
                    draftOp = null
                } else if (tool == PhotoTool.SHAPES && shapeKind != PhotoShape.ARROW) {
                    val point = pointOutput(event.x, event.y, clampToPhoto = true) ?: return false
                    parent?.requestDisallowInterceptTouchEvent(true)
                    shapeStartOut = point
                    draftOp = null
                } else {
                    val point = pointSource(event.x, event.y, clampToPhoto = true) ?: return false
                    parent?.requestDisallowInterceptTouchEvent(true)
                    if (tool == PhotoTool.SHAPES) {
                        shapeStart = point
                        draftOp = null
                    } else {
                        strokePoints.clear()
                        strokePoints += point
                        draftOp = if (tool == PhotoTool.PEN) {
                            PhotoOp.Draw(strokePoints, drawColor, drawWidth)
                        } else {
                            PhotoOp.HidePaint(
                                strokePoints,
                                PhotoGeometry.hideBrushWidth(sourceW.toDouble(), sourceH.toDouble()),
                            )
                        }
                    }
                }
                invalidate()
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                val start = boxStart
                if (tool == PhotoTool.HIDE_BOX) {
                    if (start == null) return false
                    val point = pointOutput(event.x, event.y, clampToPhoto = true) ?: return false
                    draftOp = PhotoGeometry.hideBoxFromOutputDrag(
                        start, point, photoW, photoH, sourceW, sourceH, transform,
                    )
                    invalidate()
                    return true
                }
                if (tool == PhotoTool.SHAPES) {
                    val widthPx = PhotoGeometry.strokeWidthPx(drawWidth, sourceW.toDouble(), sourceH.toDouble())
                    if (shapeKind == PhotoShape.ARROW) {
                        val startSource = shapeStart ?: return false
                        val point = pointSource(event.x, event.y, clampToPhoto = true) ?: return false
                        draftOp = PhotoGeometry.shapeFrom(
                            PhotoShape.ARROW, startSource, point, sourceW.toDouble(), sourceH.toDouble(),
                            widthPx, drawColor, drawWidth,
                        )
                    } else {
                        val startOut = shapeStartOut ?: return false
                        val point = pointOutput(event.x, event.y, clampToPhoto = true) ?: return false
                        draftOp = PhotoGeometry.shapeFromOutputDrag(
                            shapeKind, startOut, point, photoW, photoH, sourceW, sourceH, transform,
                            widthPx, drawColor, drawWidth,
                        )
                    }
                    invalidate()
                    return true
                }
                val points = strokePoints
                if (points.isEmpty()) return false
                val point = pointSource(event.x, event.y, clampToPhoto = true) ?: return false
                val last = points.last()
                val widthPx = if (tool == PhotoTool.PEN) {
                    PhotoGeometry.strokeWidthPx(drawWidth, sourceW.toDouble(), sourceH.toDouble())
                } else {
                    PhotoGeometry.hideBrushWidth(sourceW.toDouble(), sourceH.toDouble())
                }
                val threshold = max(0.5, widthPx * 0.12)
                if (hypot(point.x - last.x, point.y - last.y) >= threshold) {
                    points += point
                    invalidate()
                }
                return true
            }
            MotionEvent.ACTION_UP -> {
                parent?.requestDisallowInterceptTouchEvent(false)
                val op: PhotoOp? = when (tool) {
                    PhotoTool.HIDE_BOX -> (draftOp as? PhotoOp.HideBox)
                    PhotoTool.SHAPES -> (draftOp as? PhotoOp.Shape)
                    PhotoTool.PEN -> if (strokePoints.isNotEmpty()) {
                        PhotoOp.Draw(strokePoints.toList(), drawColor, drawWidth)
                    } else null
                    PhotoTool.HIDE_PAINT -> if (strokePoints.isNotEmpty()) {
                        PhotoOp.HidePaint(
                            strokePoints.toList(),
                            PhotoGeometry.hideBrushWidth(sourceW.toDouble(), sourceH.toDouble()),
                        )
                    } else null
                    else -> null
                }
                clearGesture()
                invalidate()
                performClick()
                if (op != null) onOpCommitted?.invoke(op)
                return true
            }
            MotionEvent.ACTION_CANCEL -> {
                parent?.requestDisallowInterceptTouchEvent(false)
                clearGesture()
                invalidate()
                return true
            }
        }
        return false
    }

    private fun onTextTouch(event: MotionEvent): Boolean {
        val current = selectedTextOp()
        if (current == null) {
            if (event.actionMasked == MotionEvent.ACTION_DOWN) {
                val hit = textIndexAt(event.x, event.y)
                if (hit != null) {
                    onTextPicked?.invoke(hit)
                    return true
                }
            }
            return false
        }
        val original = current
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val hit = textIndexAt(event.x, event.y)
                if (hit != null && hit != selectedText) {
                    onTextPicked?.invoke(hit)
                    return true
                }
                textGestureStart = original
                pinchActive = false
                pinchStartText = null
                lastViewX = event.x
                lastViewY = event.y
                parent?.requestDisallowInterceptTouchEvent(true)
                return true
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                if (event.pointerCount >= 2) {
                    val current = textPreview ?: original
                    pinchStartText = current
                    pinchStartDist = hypot(
                        (event.getX(0) - event.getX(1)).toDouble(),
                        (event.getY(0) - event.getY(1)).toDouble(),
                    )
                    pinchActive = true
                }
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                val base = pinchStartText ?: textPreview ?: original
                if (event.pointerCount >= 2) {
                    if (!pinchActive || pinchStartDist <= 0.0) {
                        pinchStartText = base
                        pinchStartDist = hypot(
                            (event.getX(0) - event.getX(1)).toDouble(),
                            (event.getY(0) - event.getY(1)).toDouble(),
                        )
                        pinchActive = true
                    } else {
                        val dist = hypot(
                            (event.getX(0) - event.getX(1)).toDouble(),
                            (event.getY(0) - event.getY(1)).toDouble(),
                        )
                        val newSize = PhotoGeometry.clampTextSize(
                            base.size * dist / pinchStartDist,
                            sourceW.toDouble(), sourceH.toDouble(),
                        )
                        val resized = base.copy(size = newSize)
                        textPreview = resized.copy(at = clampText(resized))
                    }
                    return true
                }
                if (pinchActive) {
                    // One finger lifted after a pinch: continue as a drag from here.
                    pinchActive = false
                    pinchStartText = null
                    lastViewX = event.x
                    lastViewY = event.y
                    return true
                }
                val cur = textPreview ?: original
                val from = pointSource(lastViewX, lastViewY, clampToPhoto = false) ?: return false
                val to = pointSource(event.x, event.y, clampToPhoto = false) ?: return false
                val wanted = cur.copy(at = PhotoPoint(cur.at.x + (to.x - from.x), cur.at.y + (to.y - from.y)))
                textPreview = wanted.copy(at = clampText(wanted))
                lastViewX = event.x
                lastViewY = event.y
                return true
            }
            MotionEvent.ACTION_POINTER_UP -> {
                if (event.pointerCount == 2) {
                    pinchActive = false
                    pinchStartText = null
                    val remaining = if (event.actionIndex == 0) 1 else 0
                    lastViewX = event.getX(remaining)
                    lastViewY = event.getY(remaining)
                }
                return true
            }
            MotionEvent.ACTION_UP -> {
                parent?.requestDisallowInterceptTouchEvent(false)
                val updated = textPreview
                textPreview = null
                pinchActive = false
                pinchStartText = null
                textGestureStart = null
                invalidate()
                performClick()
                if (updated != null && updated != original) onTextCommitted?.invoke(updated)
                return true
            }
            MotionEvent.ACTION_CANCEL -> {
                parent?.requestDisallowInterceptTouchEvent(false)
                clearGesture()
                invalidate()
                return true
            }
        }
        return false
    }

    private fun onCropTouch(event: MotionEvent): Boolean {
        val rect = cropRect ?: return false
        val fit = fitRect()
        if (fit.width <= 0.0 || fit.height <= 0.0) return false
        val point = PhotoGeometry.viewToPhoto(event.x.toDouble(), event.y.toDouble(), fit, photoW, photoH)
        val scale = fit.width / photoW // uniform: the fit keeps the photo's aspect
        val tolerance = (24.0 * density) / scale
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val handle = PhotoGeometry.hitCrop(rect, point.x, point.y, tolerance)
                if (handle == CropHandle.NONE) return false
                activeHandle = handle
                startRect = rect
                startPoint = point
                parent?.requestDisallowInterceptTouchEvent(true)
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                if (activeHandle == CropHandle.NONE) return false
                val start = startRect ?: return false
                val next = PhotoGeometry.dragCrop(
                    start, cropBounds, activeHandle, point.x - startPoint.x, point.y - startPoint.y,
                    aspect, minCropSide,
                )
                if (!PhotoGeometry.cropEquals(next, rect)) {
                    cropRect = next
                    onCropChanged?.invoke(next)
                }
                return true
            }
            MotionEvent.ACTION_UP -> {
                if (activeHandle == CropHandle.NONE) return false
                activeHandle = CropHandle.NONE
                startRect = null
                parent?.requestDisallowInterceptTouchEvent(false)
                performClick()
                return true
            }
            MotionEvent.ACTION_CANCEL -> {
                activeHandle = CropHandle.NONE
                startRect = null
                parent?.requestDisallowInterceptTouchEvent(false)
                return true
            }
        }
        return false
    }

    override fun performClick(): Boolean {
        super.performClick()
        return true
    }
}
