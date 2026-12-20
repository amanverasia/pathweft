@file:Suppress("DEPRECATION")
package org.estudely.pathweft

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.*
import android.os.Bundle
import android.provider.Settings
import android.text.TextPaint
import android.text.TextUtils
import android.view.*
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityNodeProvider
import kotlin.math.*

/** Positions and touch coordinates are in dp. Pan is applied after the radial layout. */
internal class NetworkMapView(context: Context, private val look: Look) : View(context) {
    var onSelect: (MapNode?) -> Unit = {}
    var onViewportChanged: ((Boolean) -> Unit)? = null
    private val ink = TextPaint(Paint.ANTI_ALIAS_FLAG).apply { strokeCap = Paint.Cap.ROUND }
    private val dash = DashPathEffect(floatArrayOf(6f, 5f), 0f)
    private val density = look.density
    private var graph: MapGraph? = null
    private var layout = MapLayout(emptyList())
    private var previous = emptyMap<String, MapPoint>()
    private var animator: ValueAnimator? = null
    private var progress = 1f
    private var zoom = 1f
    private var panX = 0f
    private var panY = 0f
    private var preview = 1f
    private var focus = -1
    private var hovered = -1
    private var pendingTapId: String? = null
    private val ids = mutableMapOf<String, Int>()
    private var nextId = 1

    init {
        id = R.id.network_map_view
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
        isFocusable = true
    }

    private fun fontScale() = resources.configuration.fontScale.coerceIn(0.85f, 1.5f)
    private fun notifyViewport() =
        onViewportChanged?.invoke(abs(zoom * preview - 1f) > 0.02f || abs(panX) > 2f || abs(panY) > 2f)
    private fun displayed() = NetworkMapModel.displayedPoints(layout, previous, progress, panX, panY, preview)

    fun recenter() {
        zoom = 1f
        panX = 0f
        panY = 0f
        preview = 1f
        arrange()
        notifyViewport()
    }

    fun show(value: MapGraph) {
        if (value == graph) return
        graph = value
        contentDescription = value.summary
        arrange(true)
    }

    private fun arrange(animate: Boolean = false) {
        val value = graph ?: return
        if (width == 0 || height == 0) return
        val wDp = width / density
        val hDp = height / density
        val next = NetworkMapModel.layout(value, wDp, hDp, zoom, fontScale = fontScale())
        val (clampedX, clampedY) = NetworkMapModel.clampPan(next, wDp, hDp, panX, panY)
        panX = clampedX
        panY = clampedY
        notifyViewport()
        animator?.cancel()
        previous = layout.points.associateBy { it.node.id }
        layout = next
        ids.keys.retainAll(next.points.map { it.node.id }.toSet())
        next.points.forEach { ids.getOrPut(it.node.id) { nextId++ } }
        if (focus !in ids.values) focus = -1
        if (hovered !in ids.values) hovered = -1
        sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
        progress = 1f
        if (animate && previous.isNotEmpty() &&
            Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) != 0f) {
            animator = ValueAnimator.ofFloat(0f, 1f).apply {
                duration = 250
                addUpdateListener { progress = it.animatedValue as Float; invalidate() }
                start()
            }
        }
        invalidate()
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) = arrange()
    override fun onDetachedFromWindow() {
        animator?.cancel()
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        val moving = displayed()
        if (moving.isEmpty()) return
        canvas.save()
        canvas.scale(density, density)
        if (graph?.running == true && moving.size == 1) {
            val emptyRadius = (.30f * min(width / density, height / density)).coerceIn(96f, 150f) * zoom * preview
            ink.style = Paint.Style.STROKE
            ink.strokeWidth = 2f
            ink.color = look.line
            ink.alpha = 255
            ink.pathEffect = dash
            canvas.drawCircle(moving.first().x, moving.first().y, emptyRadius, ink)
            ink.pathEffect = null
        }
        val byId = moving.associateBy { it.node.id }
        for (p in moving.drop(1)) {
            if (p.node.id == "internet") continue
            val from = byId[p.node.parent] ?: moving.first()
            val dx = p.x - from.x
            val dy = p.y - from.y
            val length = hypot(dx, dy).coerceAtLeast(1f)
            val edges = p.node.transports.size.coerceAtLeast(1)
            ink.style = Paint.Style.STROKE
            ink.strokeWidth = 3f
            ink.color = look.live
            ink.alpha = (145 * opacity(p)).toInt()
            ink.pathEffect = if (p.node.dashed) dash else null
            repeat(edges) {
                val offset = (it - (edges - 1) / 2f) * 5 / length
                canvas.drawLine(from.x - dy * offset, from.y + dx * offset, p.x - dy * offset, p.y + dx * offset, ink)
            }
            ink.pathEffect = null
            for (i in 1..p.node.rings) {
                val t = i.toFloat() / (p.node.rings + 1)
                ring(canvas, from.x + dx * t, from.y + dy * t, look.live, opacity(p))
            }
        }
        if (progress < 1f) {
            val anchor = layout.points.firstOrNull()
            previous.values.filter { it.node.id !in byId }.forEach { old ->
                val dx = if (anchor != null) anchor.x + (old.x - anchor.x) * preview + panX else old.x + panX
                val dy = if (anchor != null) anchor.y + (old.y - anchor.y) * preview + panY else old.y + panY
                val box = old.label?.let {
                    val sx = dx - old.x; val sy = dy - old.y
                    Box(it.left + sx, it.top + sy, it.right + sx, it.bottom + sy)
                }
                drawNode(canvas, old.copy(x = dx, y = dy, label = box), 1f - progress)
            }
        }
        moving.forEach { drawNode(canvas, it, opacity(it)) }
        canvas.restore()
    }

    private fun opacity(p: MapPoint) = if (p.node.id in previous) 1f else progress

    private fun ring(canvas: Canvas, x: Float, y: Float, color: Int, opacity: Float) {
        ink.style = Paint.Style.FILL
        ink.color = look.ground
        ink.alpha = (255 * opacity).toInt()
        canvas.drawCircle(x, y, 5.5f, ink)
        ink.style = Paint.Style.STROKE
        ink.strokeWidth = 2.8f
        ink.color = color
        ink.alpha = (255 * opacity).toInt()
        canvas.drawCircle(x, y, 5.5f, ink)
    }

    private fun drawNode(canvas: Canvas, point: MapPoint, opacity: Float) {
        val (node, x, y, box) = point
        val alpha = (255 * opacity).toInt()
        val me = node.ring == 0
        val cluster = node.members.isNotEmpty()
        val radius = when {
            cluster -> 17f
            me || point.compact && node.contact != null -> 12f
            else -> 7.5f
        }
        if (me || cluster || node.contact != null) {
            if (node.directEstimated && node.contact != null && !me && !cluster) {
                ink.style = Paint.Style.FILL
                ink.color = look.tint
                ink.alpha = alpha
                canvas.drawCircle(x, y, radius + 4.5f, ink)
                ink.style = Paint.Style.STROKE
                ink.strokeWidth = 2f
                ink.color = look.live
                ink.alpha = alpha
                canvas.drawCircle(x, y, radius + 3.5f, ink)
            }
            ink.style = Paint.Style.FILL
            if (me) {
                ink.color = if (graph?.running == true) look.tint else look.line
                ink.alpha = alpha
                canvas.drawCircle(x, y, 22f, ink)
            }
            ink.color = if (me && graph?.running == false) look.none else look.live
            ink.alpha = alpha
            canvas.drawCircle(x, y, radius, ink)
        } else {
            if (node.id == "internet") ink.pathEffect = dash
            ring(canvas, x, y, look.none, opacity)
            ink.pathEffect = null
        }
        ink.style = Paint.Style.FILL
        ink.typeface = look.semibold
        ink.textAlign = Paint.Align.CENTER
        if (node.waiting) {
            ink.color = look.wait
            ink.alpha = alpha
            canvas.drawCircle(x + radius, y - radius, 4f, ink)
        }
        val fs = fontScale()
        if (box != null) {
            ink.color = look.ink
            ink.alpha = alpha
            ink.textSize = 13.5f * fs
            val right = (box.left + box.right) / 2 >= x
            ink.textAlign = when { me -> Paint.Align.CENTER; right -> Paint.Align.LEFT; else -> Paint.Align.RIGHT }
            val anchor = when { me -> x; right -> box.left; else -> box.right }
            val maxW = 96f * fs
            canvas.drawText(TextUtils.ellipsize(node.name, ink, maxW, TextUtils.TruncateAt.END).toString(), anchor, box.top + 14f * fs, ink)
            ink.color = look.soft
            ink.alpha = alpha
            ink.textSize = 11f * fs
            ink.typeface = look.medium
            canvas.drawText(TextUtils.ellipsize(node.caption, ink, maxW, TextUtils.TruncateAt.END).toString(), anchor, box.top + 29f * fs, ink)
        } else if (cluster || node.contact != null) {
            ink.color = look.onLive
            ink.alpha = alpha
            ink.textSize = 11f * fs
            val initials = node.name.split(' ').filter { it.isNotEmpty() }.take(2).joinToString("") { it.take(1) }
            canvas.drawText(if (cluster) node.name else initials.uppercase(), x, y + 4f * fs, ink)
        }
        node.badge?.let {
            ink.color = look.soft
            ink.alpha = alpha
            ink.textAlign = Paint.Align.CENTER
            ink.textSize = 12f * fs
            canvas.drawText(it, x, y - 15, ink)
        }
    }

    private fun hit(event: MotionEvent) = NetworkMapModel.hitTest(MapLayout(displayed()), event.x / density, event.y / density)

    private val pinch = ScaleGestureDetector(context, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
        override fun onScaleBegin(detector: ScaleGestureDetector): Boolean {
            pendingTapId = null
            return true
        }
        override fun onScale(detector: ScaleGestureDetector): Boolean {
            preview = (preview * zoom * detector.scaleFactor).coerceIn(.6f, 2.5f) / zoom
            notifyViewport()
            invalidate()
            return true
        }
        override fun onScaleEnd(detector: ScaleGestureDetector) {
            zoom *= preview
            preview = 1f
            arrange()
        }
    }).apply { isQuickScaleEnabled = false }

    private val gestures = GestureDetector(context, object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(e: MotionEvent): Boolean {
            pendingTapId = null
            return true
        }
        override fun onSingleTapUp(e: MotionEvent): Boolean {
            pendingTapId = hit(e)?.id
            return false
        }
        override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
            val id = pendingTapId
            pendingTapId = null
            onSelect(id?.let { tapped -> layout.points.find { it.node.id == tapped }?.node })
            return true
        }
        override fun onDoubleTap(e: MotionEvent): Boolean {
            pendingTapId = null
            recenter()
            return true
        }
        override fun onScroll(e1: MotionEvent?, e2: MotionEvent, distanceX: Float, distanceY: Float): Boolean {
            pendingTapId = null
            if (!pinch.isInProgress && width > 0 && height > 0) {
                val (cx, cy) = NetworkMapModel.clampPan(layout, width / density, height / density,
                    panX - distanceX / density, panY - distanceY / density)
                panX = cx
                panY = cy
                notifyViewport()
                invalidate()
            }
            return true
        }
    })

    override fun onTouchEvent(event: MotionEvent): Boolean {
        pinch.onTouchEvent(event)
        gestures.onTouchEvent(event)
        if (event.actionMasked == MotionEvent.ACTION_UP) sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
        return true
    }

    private fun event(id: Int, type: Int) {
        if (id < 0) return
        val event = AccessibilityEvent.obtain(type)
        event.setSource(this, id)
        event.packageName = context.packageName
        parent?.requestSendAccessibilityEvent(this, event)
    }

    private fun reveal(point: MapPoint) {
        if (width == 0 || height == 0) return
        val wDp = width / density
        val hDp = height / density
        if (point.x in 24f..(wDp - 24f) && point.y in 24f..(hDp - 24f)) return
        val raw = layout.points.find { it.node.id == point.node.id } ?: return
        val anchor = layout.points.firstOrNull()
        val scaledX = if (anchor != null) anchor.x + (raw.x - anchor.x) * preview else raw.x
        val scaledY = if (anchor != null) anchor.y + (raw.y - anchor.y) * preview else raw.y
        val (cx, cy) = NetworkMapModel.clampPan(layout, wDp, hDp, wDp / 2f - scaledX, hDp / 2f - scaledY)
        panX = cx
        panY = cy
        notifyViewport()
        invalidate()
        sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
    }

    override fun dispatchHoverEvent(event: MotionEvent): Boolean {
        if (!context.getSystemService(android.view.accessibility.AccessibilityManager::class.java).isTouchExplorationEnabled)
            return super.dispatchHoverEvent(event)
        val id = if (event.action == MotionEvent.ACTION_HOVER_EXIT) -1 else ids[hit(event)?.id] ?: -1
        if (id != hovered) {
            event(hovered, AccessibilityEvent.TYPE_VIEW_HOVER_EXIT)
            event(id, AccessibilityEvent.TYPE_VIEW_HOVER_ENTER)
            hovered = id
        }
        return id >= 0
    }

    private val provider = object : AccessibilityNodeProvider() {
        override fun createAccessibilityNodeInfo(virtualViewId: Int): AccessibilityNodeInfo? {
            val host = this@NetworkMapView
            val current = displayed()
            if (virtualViewId == HOST_VIEW_ID) return AccessibilityNodeInfo.obtain(host).apply {
                host.onInitializeAccessibilityNodeInfo(this)
                current.forEach { addChild(host, ids.getValue(it.node.id)) }
            }
            val p = current.find { ids[it.node.id] == virtualViewId } ?: return null
            return AccessibilityNodeInfo.obtain().apply {
                setSource(host, virtualViewId)
                setParent(host)
                val index = current.indexOf(p)
                if (index > 0) setTraversalAfter(host, ids.getValue(current[index - 1].node.id))
                packageName = context.packageName
                className = "android.widget.Button"
                contentDescription = p.node.description
                isEnabled = true
                isClickable = true
                isFocusable = true
                isAccessibilityFocused = focus == virtualViewId
                addAction(AccessibilityNodeInfo.ACTION_CLICK)
                addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SHOW_ON_SCREEN)
                addAction(if (isAccessibilityFocused) AccessibilityNodeInfo.ACTION_CLEAR_ACCESSIBILITY_FOCUS
                    else AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS)
                val x = look.px(p.x)
                val y = look.px(p.y)
                val r = look.px(24f)
                val bounds = Rect(x - r, y - r, x + r, y + r)
                setBoundsInParent(bounds)
                isVisibleToUser = host.isShown && bounds.intersects(0, 0, width, height)
                val origin = IntArray(2)
                host.getLocationOnScreen(origin)
                bounds.offset(origin[0], origin[1])
                setBoundsInScreen(bounds)
            }
        }

        override fun findFocus(focus: Int): AccessibilityNodeInfo? =
            if (focus == AccessibilityNodeInfo.FOCUS_ACCESSIBILITY && this@NetworkMapView.focus >= 0)
                createAccessibilityNodeInfo(this@NetworkMapView.focus) else null

        override fun performAction(virtualViewId: Int, action: Int, arguments: Bundle?): Boolean {
            if (virtualViewId == HOST_VIEW_ID) return performAccessibilityAction(action, arguments)
            val p = displayed().find { ids[it.node.id] == virtualViewId } ?: return false
            when (action) {
                AccessibilityNodeInfo.ACTION_CLICK -> onSelect(p.node)
                AccessibilityNodeInfo.AccessibilityAction.ACTION_SHOW_ON_SCREEN.id -> reveal(p)
                AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS -> {
                    if (focus == virtualViewId) return false
                    reveal(p)
                    event(focus, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUS_CLEARED)
                    focus = virtualViewId
                    event(focus, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUSED)
                }
                AccessibilityNodeInfo.ACTION_CLEAR_ACCESSIBILITY_FOCUS -> {
                    if (focus != virtualViewId) return false
                    event(focus, AccessibilityEvent.TYPE_VIEW_ACCESSIBILITY_FOCUS_CLEARED)
                    focus = -1
                }
                else -> return false
            }
            return true
        }
    }
    override fun getAccessibilityNodeProvider(): AccessibilityNodeProvider = provider
}
