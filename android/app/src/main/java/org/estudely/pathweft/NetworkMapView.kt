@file:Suppress("DEPRECATION")
package org.estudely.pathweft

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.*
import android.graphics.drawable.Drawable
import android.graphics.text.LineBreaker
import android.os.Bundle
import android.os.SystemClock
import android.provider.Settings
import android.text.Layout
import android.text.StaticLayout
import android.text.TextDirectionHeuristics
import android.text.TextPaint
import android.text.TextUtils
import android.view.*
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityNodeProvider
import kotlin.math.*

/** Draws what [NetworkMapLayout] worked out. Positions and touch coordinates are in dp. */
internal class NetworkMapView(context: Context, private val look: Look) : View(context) {
    var onSelect: (MapNode?) -> Unit = {}
    var onViewportChanged: ((Boolean) -> Unit)? = null
    private val ink = TextPaint(Paint.ANTI_ALIAS_FLAG).apply { strokeCap = Paint.Cap.ROUND }
    private val dash = DashPathEffect(floatArrayOf(6f, 5f), 0f)
    private val dotted = DashPathEffect(floatArrayOf(1.5f, 7f), 0f)
    private val circleDash = DashPathEffect(floatArrayOf(5f, 4f), 0f)
    private val searchDash = DashPathEffect(floatArrayOf(4f, 6f), 0f)
    private val path = Path()
    private val density = look.density
    private var graph: MapGraph? = null
    private var layout = MapLayout()
    private var previous = emptyMap<String, MapPoint>()
    private var animator: ValueAnimator? = null
    private val dots = MapDots()
    /** A dot of a message runs. */
    val moving get() = dots.running
    /** Pictures in tests: a dot that stands still after this part of its way. */
    private var still: Pair<NetworkMove, Float>? = null
    private var progress = 1f
    private var zoom = 1f
    private var panX = 0f
    private var panY = 0f
    /** The circle of the person whose card is open, and where the picture was before it made room for the card. */
    private var markedId: String? = null
    private var marked: MapNode? = null
    private var beforeCard: MapPos? = null
    /** How much of the height the open card leaves free. */
    private var freeHeight: Float? = null
    /** The height of the tray, which lies over the bottom of the picture. */
    var trayDp = 0f
    private var focus = -1
    private var hovered = -1
    private var pendingTapId: String? = null
    private val ids = mutableMapOf<String, Int>()
    private var nextId = 1
    private val initials = mutableMapOf<String, String>()
    private val drawables = mutableMapOf<Int, Drawable?>()
    // Texts of more than one line, made once per arrangement.
    private var cloudTitle: StaticLayout? = null
    private var cloudSub: StaticLayout? = null
    private var emptyTitle: StaticLayout? = null
    private var emptyBody: StaticLayout? = null
    private var relayText: StaticLayout? = null

    init {
        id = R.id.network_map_view
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
        isFocusable = true
    }

    private fun fontScale() = resources.configuration.fontScale
    private fun isRtl() = layoutDirection == View.LAYOUT_DIRECTION_RTL
    private fun notifyViewport() =
        onViewportChanged?.invoke(abs(zoom - 1f) > 0.02f || abs(panX) > 2f || abs(panY) > 2f)
    private fun onScreen() = NetworkMapLayout.onScreen(
        NetworkMapLayout.between(layout, previous, progress), zoom, panX, panY)

    private fun panTo(x: Float, y: Float) {
        val (cx, cy) = NetworkMapLayout.clampPan(layout, width / density, freeHeight ?: (height / density), zoom, x, y)
        panX = cx
        panY = cy
        notifyViewport()
        invalidate()
    }

    fun recenter() {
        zoom = 1f
        beforeCard = null
        panTo(0f, 0f)
        sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
    }

    fun show(value: MapGraph) {
        if (value == graph) return
        graph = value
        contentDescription = value.summary
        arrange(true)
    }

    /** Runs a dot for each of [moves], one after the other, unless nobody can see it. */
    fun run(moves: List<NetworkMove>) {
        if (moves.isEmpty() || !isShown || windowVisibility != VISIBLE) return
        dots.add(moves)
        invalidate()
    }

    fun stopDots() {
        if (!dots.running) return
        dots.clear()
        invalidate()
    }

    /** For pictures in tests. */
    fun hold(move: NetworkMove, part: Float) {
        still = move to part
        invalidate()
    }

    private fun arrange(animate: Boolean = false) {
        val value = graph ?: return
        if (width == 0 || height == 0) return
        val next = NetworkMapLayout.layout(value, width / density, height / density, fontScale(), isRtl())
        val before = NetworkMapLayout.between(layout, previous, progress)
        animator?.cancel()
        previous = layout.points.associateBy { it.node.id }
        layout = next
        makeTexts(value)
        marked = markedId?.let(::circleOf)
        panTo(panX, panY)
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
        dots.rearrange(before, NetworkMapLayout.between(layout, previous, progress), SystemClock.uptimeMillis())
        invalidate()
    }

    /** The canvas is scaled by density, so these are made in dp: letters and width alike. */
    private fun makeTexts(value: MapGraph) {
        val fs = layout.fontScale
        fun text(text: String?, box: Box?, side: Float, size: Float, face: Typeface, color: Int, lines: Int,
            align: Layout.Alignment): StaticLayout? {
            if (text.isNullOrEmpty() || box == null) return null
            val paint = TextPaint(Paint.ANTI_ALIAS_FLAG).apply { textSize = size * fs; typeface = face; this.color = color }
            return StaticLayout.Builder.obtain(text, 0, text.length, paint, (box.right - box.left - 2 * side).toInt().coerceAtLeast(20))
                .setAlignment(align).setMaxLines(lines).setEllipsize(TextUtils.TruncateAt.END).setIncludePad(false)
                .setBreakStrategy(if (align == Layout.Alignment.ALIGN_CENTER) LineBreaker.BREAK_STRATEGY_BALANCED else LineBreaker.BREAK_STRATEGY_SIMPLE)
                .setTextDirection(if (layout.rtl) TextDirectionHeuristics.FIRSTSTRONG_RTL else TextDirectionHeuristics.FIRSTSTRONG_LTR)
                .build()
        }
        // Left in left-to-right and right in right-to-left, whatever the direction of the words.
        fun start(text: String?) = if (TextDirectionHeuristics.FIRSTSTRONG_LTR.isRtl(text.orEmpty(), 0, text.orEmpty().length) == layout.rtl)
            Layout.Alignment.ALIGN_NORMAL else Layout.Alignment.ALIGN_OPPOSITE
        cloudTitle = text(value.cloud?.title, layout.cloudText, 0f, 13.5f, look.semibold, look.ink, 2, start(value.cloud?.title))
        cloudSub = text(value.cloud?.sub, layout.cloudText, 0f, 12f, look.medium, look.soft,
            3 - (cloudTitle?.lineCount ?: 0), start(value.cloud?.sub))
        emptyTitle = text(value.emptyTitle, layout.emptyTitle, 0f, 16f, look.semibold, look.ink, 2, Layout.Alignment.ALIGN_CENTER)
        emptyBody = text(value.emptyBody, layout.emptyBody, 0f, 13.5f, look.medium, look.soft, 9, Layout.Alignment.ALIGN_CENTER)
        relayText = text(value.relaySentence, layout.relayBox, 16f, 13.5f, look.medium, look.soft, 9, start(value.relaySentence))
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) = arrange()

    /** Also when the page is no longer in front, or the list is shown. */
    override fun onVisibilityAggregated(isVisible: Boolean) {
        super.onVisibilityAggregated(isVisible)
        if (!isVisible) dots.clear()
    }

    override fun onDetachedFromWindow() {
        animator?.cancel()
        dots.clear()
        super.onDetachedFromWindow()
    }

    private fun fill(color: Int) {
        ink.style = Paint.Style.FILL
        ink.pathEffect = null
        ink.color = color
    }

    private fun stroke(color: Int, width: Float, effect: PathEffect? = null) {
        ink.style = Paint.Style.STROKE
        ink.strokeWidth = width
        ink.pathEffect = effect
        ink.color = color
    }

    private fun drawIcon(canvas: Canvas, res: Int, x: Float, y: Float, size: Float, color: Int) {
        val icon = drawables.getOrPut(res) { context.getDrawable(res)?.mutate()?.apply { setBounds(0, 0, 96, 96) } } ?: return
        icon.setTint(color)
        canvas.save()
        canvas.translate(x - size / 2f, y - size / 2f)
        canvas.scale(size / 96f, size / 96f)
        icon.draw(canvas)
        canvas.restore()
    }

    /** With a person's card open, only this phone and the way to that person keep their full colour. */
    private fun strength(id: String): Float {
        val person = marked ?: return 1f
        if (person.id == "me" || person.id == ConnectionLink.INTERNET.key) return 1f
        val lit = id == person.id || id == "me" || id == person.parent ||
            (id == ConnectionLink.INTERNET.key && person.place == MapPlace.INTERNET)
        return if (lit) 1f else 0.28f
    }

    override fun onDraw(canvas: Canvas) {
        val shown = NetworkMapLayout.between(layout, previous, progress)
        val me = shown.points.firstOrNull() ?: return
        val value = graph ?: return
        canvas.save()
        canvas.scale(density, density)
        // The same as NetworkMapLayout.onScreen: larger or smaller around this phone, then moved.
        canvas.translate(me.x + panX, me.y + panY)
        canvas.scale(zoom, zoom)
        canvas.translate(-me.x, -me.y)
        // The horizon: a wide circle under this phone, filled like the bar at the top.
        val radius = width / density * 1.44f
        fill(look.bar)
        canvas.drawCircle(me.x, me.y + radius, radius, ink)
        stroke(look.line, 1.5f)
        canvas.drawCircle(me.x, me.y + radius, radius, ink)
        if (value.running && value.emptyTitle != null) {
            stroke(look.none, 1.6f, searchDash)
            canvas.drawCircle(me.x, me.y, 58f, ink)
        }
        val byId = shown.points.associateBy { it.node.id }
        // The way to the marked person comes last, over the others where they share a gap.
        for (line in shown.lines.sortedBy { min(strength(it.fromId), strength(it.toId)) }) drawLine(canvas, line, byId[line.toId]?.node, value.cloud)
        for (point in shown.points) {
            val alpha = strength(point.node.id) * if (point.node.id in previous || previous.isEmpty()) 1f else progress
            val layer = if (alpha < 1f) canvas.saveLayerAlpha(point.x - 120f, point.y - 40f, point.x + 120f,
                point.y + 120f, (255 * alpha).toInt()) else canvas.save()
            drawNode(canvas, point, value)
            canvas.restoreToCount(layer)
        }
        drawTexts(canvas, shown, value)
        val held = still
        val dot = if (held != null) MapDots.place(shown, held.first, held.second) else dots.at(shown, SystemClock.uptimeMillis())
        if (dot != null) {
            fill(if (dot.internet) look.sky else look.live)
            ink.alpha = 77
            canvas.drawCircle(dot.at.x, dot.at.y, 11f, ink)
            fill(look.ink)
            canvas.drawCircle(dot.at.x, dot.at.y, 6.5f, ink)
        }
        canvas.restore()
        if (dots.running) postInvalidateOnAnimation()
    }

    private fun drawLine(canvas: Canvas, line: MapLine, node: MapNode?, cloud: MapCloud?) {
        val internet = line.fromId == ConnectionLink.INTERNET.key
        val color = if (!internet) look.live else if (cloud?.off == true) look.none else look.sky
        val alpha = (255 * min(strength(line.fromId), strength(line.toId))).toInt()
        stroke(color, 3f, when {
            internet -> if (line.toId != "me" || cloud?.dashed == true) dotted else null
            node?.dashed == true -> dash
            else -> null
        })
        ink.alpha = alpha
        path.reset()
        line.pieces.forEachIndexed { i, piece ->
            if (i == 0) path.moveTo(piece.from.x, piece.from.y)
            path.cubicTo(piece.c1.x, piece.c1.y, piece.c2.x, piece.c2.y, piece.to.x, piece.to.y)
        }
        canvas.drawPath(path, ink)
        line.sign?.let { sign ->
            val icon = signIcon(node?.sector) ?: return@let
            // First the ground, so that the line does not shine through a pale sign.
            fill(look.bar)
            canvas.drawCircle(sign.x, sign.y, NetworkMapLayout.SIGN, ink)
            val layer = if (alpha < 255) canvas.saveLayerAlpha(sign.x - 16f, sign.y - 16f, sign.x + 16f, sign.y + 16f, alpha)
                else canvas.save()
            fill(look.tint)
            canvas.drawCircle(sign.x, sign.y, NetworkMapLayout.SIGN, ink)
            stroke(look.live, 1.5f)
            canvas.drawCircle(sign.x, sign.y, NetworkMapLayout.SIGN, ink)
            drawIcon(canvas, icon, sign.x, sign.y, 15f, look.live)
            canvas.restoreToCount(layer)
        }
        for (ring in line.rings) {
            fill(look.bar)
            canvas.drawCircle(ring.x, ring.y, 5.5f, ink)
            stroke(color, 2.8f)
            ink.alpha = alpha
            canvas.drawCircle(ring.x, ring.y, 5.5f, ink)
        }
    }

    private fun fitText(text: String, maxWidthDp: Float, baseSize: Float): Float {
        ink.textSize = baseSize
        val width = ink.measureText(text)
        if (width <= maxWidthDp || width <= 0f) return baseSize
        return max(baseSize * 0.85f, baseSize * maxWidthDp / width)
    }

    /** A line of text in the middle of [x], a little smaller or cut off when it does not fit. */
    private fun drawCentred(canvas: Canvas, text: String, x: Float, baseline: Float, width: Float, size: Float, face: Typeface, color: Int) {
        fill(color)
        ink.typeface = face
        ink.textAlign = Paint.Align.CENTER
        ink.textSize = fitText(text, width, size)
        val fits = if (ink.measureText(text) <= width) text else TextUtils.ellipsize(text, ink, width, TextUtils.TruncateAt.END).toString()
        canvas.drawText(fits, x, baseline, ink)
    }

    private fun drawNode(canvas: Canvas, point: MapPoint, value: MapGraph) {
        val (node, x, y) = point
        val fs = layout.fontScale
        val r = NetworkMapLayout.PERSON
        when {
            node.id == "me" -> {
                val color = if (value.running) look.live else look.none
                fill(look.ground)
                canvas.drawCircle(x, y, 35f, ink)
                fill(if (value.running) look.tint else look.line)
                canvas.drawCircle(x, y, NetworkMapLayout.PHONE, ink)
                stroke(color, 2.4f)
                canvas.drawCircle(x, y, NetworkMapLayout.PHONE, ink)
                drawIcon(canvas, R.drawable.ic_map_phone, x, y, 30f, color)
                if (marked?.id == node.id) ring(canvas, x, y, 38f)
            }
            node.id == ConnectionLink.INTERNET.key -> {
                val off = value.cloud?.off == true
                val dashed = value.cloud?.dashed == true
                val w = NetworkMapLayout.CLOUD_HALF_WIDTH
                val h = NetworkMapLayout.CLOUD_HALF_HEIGHT
                fill(if (off || dashed) look.ground else look.skyTint)
                canvas.drawRoundRect(x - w, y - h, x + w, y + h, h, h, ink)
                stroke(if (off) look.none else look.sky, 2f, if (dashed) circleDash else null)
                canvas.drawRoundRect(x - w, y - h, x + w, y + h, h, h, ink)
                drawIcon(canvas, R.drawable.ic_internet_cloud, x, y, 30f, if (off) look.none else look.sky)
            }
            else -> {
                val internet = node.place == MapPlace.INTERNET
                val group = node.members.isNotEmpty()
                val color = if (internet) look.sky else look.onLive
                fill(if (!internet) look.live else if (group) look.skyTint else look.ground)
                canvas.drawCircle(x, y, r, ink)
                if (internet) {
                    stroke(look.sky, 2.4f, if (group) null else circleDash)
                    canvas.drawCircle(x, y, r, ink)
                }
                // A letter stays inside its circle at every text size.
                val size = min(if (group) 14f * fs else 18f * fs, 26f)
                val letters = if (group) node.name else initials.getOrPut(node.name) { mapInitial(node.name) }
                fill(color)
                ink.typeface = look.bold
                ink.textSize = fitText(letters, 36f, size)
                drawCentred(canvas, letters, x, y + ink.textSize * 0.36f, 36f, size, look.bold, color)
                if (marked?.id == node.id) ring(canvas, x, y, r + 4f)
                if (node.alsoInternet) {
                    fill(look.skyTint)
                    canvas.drawCircle(x + 18f, y + 15f, 10f, ink)
                    stroke(look.bar, 2f)
                    canvas.drawCircle(x + 18f, y + 15f, 10f, ink)
                    drawIcon(canvas, R.drawable.ic_internet_cloud, x + 18f, y + 15f, 13f, look.sky)
                }
                if (node.waitingCount > 0) {
                    fill(look.wait)
                    canvas.drawCircle(x + 18f, y - 16f, 9.5f, ink)
                    stroke(if (internet) look.ground else look.bar, 2f)
                    canvas.drawCircle(x + 18f, y - 16f, 9.5f, ink)
                    val count = if (node.waitingCount > 99) "99+" else node.waitingCount.toString()
                    drawCentred(canvas, count, x + 18f, y - 11.8f, 15f, if (count.length > 2) 9f else 12f, look.bold, look.onWait)
                }
                val box = point.label
                if (box != null && !group) {
                    val room = box.right - box.left
                    drawCentred(canvas, node.name, x, y + r + 18f * fs, room, 14.5f * fs, look.semibold, look.ink)
                    if (node.caption.isNotEmpty())
                        drawCentred(canvas, node.caption, x, y + r + 34f * fs, room, 12f * fs, look.medium, look.soft)
                }
            }
        }
    }

    private fun ring(canvas: Canvas, x: Float, y: Float, radius: Float) {
        stroke(look.ink, 2f)
        canvas.drawCircle(x, y, radius, ink)
    }

    private fun drawTexts(canvas: Canvas, shown: MapLayout, value: MapGraph) {
        val fs = shown.fontScale
        fun label(label: MapLabel?, text: String, size: Float, face: Typeface, color: Int) {
            if (label == null) return
            fill(color)
            ink.typeface = face
            ink.textSize = size * fs
            ink.textAlign = if (shown.rtl) Paint.Align.RIGHT else Paint.Align.LEFT
            canvas.drawText(text, label.x, label.baseline, ink)
        }
        label(shown.internetLabel, value.texts.text(MapMsg.HALF_INTERNET), 13f, look.semibold, look.sky)
        label(shown.nearLabel, value.texts.text(MapMsg.HALF_NEAR), 13f, look.semibold, look.live)
        if (shown.unknownLabel != null)
            label(shown.unknownLabel, value.texts.plural(MapPlural.UNKNOWN_DEVICES, value.unknownCount), 12f, look.medium, look.soft)
        fun text(text: StaticLayout?, x: Float, y: Float): Float {
            if (text == null) return y
            canvas.save()
            canvas.translate(x, y)
            text.draw(canvas)
            canvas.restore()
            return y + text.height
        }
        shown.cloudText?.let { box ->
            val cloud = shown.points.find { it.node.id == ConnectionLink.INTERNET.key } ?: return@let
            val height = ((cloudTitle?.height ?: 0) + (cloudSub?.height ?: 0)).toFloat()
            val top = NetworkMapLayout.cloudTextTop(cloud.y, height)
            val layer = canvas.saveLayerAlpha(box.left, top, box.right, top + height + 4f, (255 * strength(cloud.node.id)).toInt())
            text(cloudSub, box.left, text(cloudTitle, box.left, top))
            canvas.restoreToCount(layer)
        }
        shown.emptyTitle?.let { text(emptyTitle, it.left, it.top) }
        shown.emptyBody?.let { text(emptyBody, it.left, it.top) }
        val relay = relayText
        shown.relayBox?.let { box ->
            if (relay == null) return@let
            fill(look.ground)
            canvas.drawRoundRect(box.left, box.top, box.right, box.top + relay.height + 24f, 12f, 12f, ink)
            text(relay, box.left + 16f, box.top + 12f)
        }
    }

    private fun hit(event: MotionEvent) = NetworkMapLayout.hitTest(onScreen(), event.x / density, event.y / density, zoom)

    private val pinch = ScaleGestureDetector(context, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
        override fun onScaleBegin(detector: ScaleGestureDetector): Boolean {
            pendingTapId = null
            return true
        }
        override fun onScale(detector: ScaleGestureDetector): Boolean {
            zoom = (zoom * detector.scaleFactor).coerceIn(.8f, 2.5f)
            beforeCard = null
            panTo(panX, panY)
            return true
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
                beforeCard = null
                panTo(panX - distanceX / density, panY - distanceY / density)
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

    /** The circle of a person, or the +N that holds them. */
    private fun circleOf(id: String): MapNode? =
        layout.points.map { it.node }.let { all -> all.find { it.id == id } ?: all.find { node -> node.members.any { it.id == id } } }

    /** Rings the person whose card is open, or nobody. Without a card the picture goes back to where it was. */
    fun mark(id: String?) {
        markedId = id
        marked = id?.let(::circleOf)
        if (id == null) {
            freeHeight = null
            val back = beforeCard ?: MapPos(panX, panY)
            beforeCard = null
            panTo(back.x, back.y)
        }
        invalidate()
    }

    /** Moves the picture so that the person and their caption are visible above [bottomDp], where the card starts. */
    fun ensureVisible(id: String, bottomDp: Float) {
        if (width == 0 || height == 0) return
        val node = circleOf(id) ?: return
        val point = NetworkMapLayout.onScreen(layout, zoom, panX, panY).points.first { it.node.id == node.id }
        freeHeight = bottomDp.coerceAtLeast(48f)
        val bottom = max(point.label?.bottom ?: 0f, point.y + 40f) + 8f
        val top = point.y - 40f
        val x = if (point.x in 24f..(width / density - 24f)) 0f else width / density / 2f - point.x
        val y = if (bottom > bottomDp) max(bottomDp - bottom, -top) else if (top < 0f) -top else 0f
        if (x == 0f && y == 0f) return
        if (beforeCard == null) beforeCard = MapPos(panX, panY)
        panTo(panX + x, panY + y)
    }

    private fun reveal(point: MapPoint) {
        if (width == 0 || height == 0) return
        val w = width / density
        val h = freeHeight ?: (height / density - trayDp)
        if (point.x in 24f..(w - 24f) && point.y in 24f..(h - 24f)) return
        panTo(panX + w / 2f - point.x, panY + h / 2f - point.y)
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
            val current = onScreen().points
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
                addAction(if (isAccessibilityFocused) AccessibilityNodeInfo.AccessibilityAction.ACTION_CLEAR_ACCESSIBILITY_FOCUS
                    else AccessibilityNodeInfo.AccessibilityAction.ACTION_ACCESSIBILITY_FOCUS)
                val x = look.px(p.x)
                val y = look.px(p.y)
                val r = look.px(NetworkMapLayout.touchRadius(zoom))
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
            val p = onScreen().points.find { ids[it.node.id] == virtualViewId } ?: return false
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

/** The first letter of a name as a person sees it: one emoji or letter with its signs, not half of one. */
internal fun mapInitial(name: String): String {
    val text = name.trim()
    if (text.isEmpty()) return "?"
    val letters = java.text.BreakIterator.getCharacterInstance().apply { setText(text) }
    return text.substring(0, letters.next()).uppercase()
}

/** The sign of a way, on the map and in the card. */
internal fun signIcon(way: ConnectionLink?): Int? = when (way) {
    ConnectionLink.BLUETOOTH -> R.drawable.ic_bt
    ConnectionLink.SAME_WIFI -> R.drawable.ic_wifi
    ConnectionLink.WIFI_AWARE, ConnectionLink.WIFI_DIRECT, ConnectionLink.DIRECT_WIFI -> R.drawable.ic_map_no_router
    else -> null
}
