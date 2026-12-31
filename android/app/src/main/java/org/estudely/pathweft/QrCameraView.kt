package org.estudely.pathweft

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.display.DisplayManager
import android.media.ImageReader
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.util.Size
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.view.WindowManager
import kotlin.math.abs

/**
 * The Camera2 preview and QR decode, reusable inside any screen (no extra libraries beyond ZXing core).
 * The caller checks the camera permission and calls [start] only while the picture should be live and
 * [stop] on pause, tab change or after a code. Opening, closing and rapid start/stop are guarded by a
 * generation number; a camera lost to a call or another app is retried while started.
 */
@SuppressLint("ViewConstructor")
internal class QrCameraView(context: Context) : TextureView(context), TextureView.SurfaceTextureListener {
    var decoder: QrFrameDecoder? = null
    /** Called on the main thread with the decoded text and its kind. */
    var onCode: ((text: String, kind: String) -> Unit)? = null
    /** The phone has no camera at all. */
    var onUnavailable: (() -> Unit)? = null
    /** A camera error or a call taking the camera; the view retries while started. */
    var onError: (() -> Unit)? = null

    private val main = Handler(Looper.getMainLooper())
    @Volatile private var started = false
    @Volatile private var generation = 0
    private var thread: HandlerThread? = null
    private var handler: Handler? = null
    private var camera: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var reader: ImageReader? = null
    private var previewSurface: Surface? = null
    private var bufferSize: Size? = null
    private var sensorOrientation = 0
    private var displayListening = false
    private val retry = Runnable { if (started && thread == null) beginOpen() }
    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) {}
        override fun onDisplayRemoved(displayId: Int) {}
        override fun onDisplayChanged(displayId: Int) {
            main.post { if (started) applyTransform() }
        }
    }

    init {
        surfaceTextureListener = this
        keepScreenOn = true
    }

    fun start() {
        if (started) return
        started = true
        main.removeCallbacks(retry)
        if (!displayListening) {
            runCatching {
                context.getSystemService(DisplayManager::class.java)?.registerDisplayListener(displayListener, main)
                displayListening = true
            }
        }
        applyTransform()
        if (isAvailable) beginOpen()
    }

    fun stop() {
        if (!started && thread == null && camera == null && session == null && reader == null) return
        started = false
        generation++
        main.removeCallbacks(retry)
        if (displayListening) {
            runCatching {
                context.getSystemService(DisplayManager::class.java)?.unregisterDisplayListener(displayListener)
            }
            displayListening = false
        }
        closeAll()
    }

    private fun closeAll() {
        runCatching { session?.close() }; session = null
        runCatching { camera?.close() }; camera = null
        runCatching { reader?.close() }; reader = null
        runCatching { previewSurface?.release() }; previewSurface = null
        thread?.quitSafely(); thread = null
        handler = null
    }

    override fun onSurfaceTextureAvailable(surface: SurfaceTexture, width: Int, height: Int) {
        applyTransform(width, height)
        if (started && thread == null) beginOpen()
    }

    override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, width: Int, height: Int) {
        applyTransform(width, height)
    }

    override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean = true
    override fun onSurfaceTextureUpdated(surface: SurfaceTexture) {}

    private fun displayRotation(): Int {
        val display = if (Build.VERSION.SDK_INT >= 30) context.display else
            @Suppress("DEPRECATION") (context.getSystemService(Context.WINDOW_SERVICE) as? WindowManager)?.defaultDisplay
        return display?.rotation ?: Surface.ROTATION_0
    }

    /** Upright, center-cropped preview for the current view size and display rotation; the decoded frame is unchanged. */
    private fun applyTransform(viewWidth: Int = width, viewHeight: Int = height) {
        val size = bufferSize ?: return
        if (viewWidth <= 0 || viewHeight <= 0) return
        val displayDegrees = when (displayRotation()) {
            Surface.ROTATION_90 -> 90
            Surface.ROTATION_180 -> 180
            Surface.ROTATION_270 -> 270
            else -> 0
        }
        val matrix = Matrix()
        matrix.setValues(cameraPreviewTransform(
            size.width, size.height, viewWidth, viewHeight, sensorOrientation, displayDegrees,
        ))
        setTransform(matrix)
    }

    @SuppressLint("MissingPermission") // the caller asks for and checks the permission before start()
    private fun beginOpen() {
        if (!started || thread != null) return
        val manager = runCatching { context.getSystemService(CameraManager::class.java) }.getOrNull()
        if (manager == null) { unavailable(); return }
        val ids = try { manager.cameraIdList } catch (_: Exception) { scheduleRetry(); return }
        if (ids.isEmpty()) { unavailable(); return }
        val id = try {
            ids.firstOrNull {
                manager.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) ==
                    CameraCharacteristics.LENS_FACING_BACK
            } ?: ids.first()
        } catch (_: Exception) { scheduleRetry(); return }
        val characteristics = try { manager.getCameraCharacteristics(id) } catch (_: Exception) {
            scheduleRetry(); return
        }
        sensorOrientation = try {
            characteristics.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
        } catch (_: Exception) { 0 }
        val size = try {
            val sizes = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                ?.getOutputSizes(ImageFormat.YUV_420_888).orEmpty()
            sizes.minByOrNull { abs(it.width * it.height - 1280 * 720) } ?: Size(640, 480)
        } catch (_: Exception) { Size(640, 480) }
        val frames = try {
            ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2)
        } catch (_: Exception) { scheduleRetry(); return }
        val gen = ++generation
        val t = HandlerThread("pathweft-camera").also { it.start() }
        val h = Handler(t.looper)
        thread = t
        handler = h
        reader = frames
        frames.setOnImageAvailableListener({ r -> decodeFrame(r, gen) }, h)
        try {
            manager.openCamera(id, object : CameraDevice.StateCallback() {
                override fun onOpened(device: CameraDevice) {
                    main.post {
                        if (gen != generation || !started) { runCatching { device.close() }; return@post }
                        camera = device
                        configure(device, frames, size, gen, h)
                    }
                }

                override fun onDisconnected(device: CameraDevice) {
                    runCatching { device.close() }
                    main.post {
                        if (gen != generation || !started) return@post
                        closeAll()
                        onError?.invoke()
                        scheduleRetry()
                    }
                }

                override fun onError(device: CameraDevice, error: Int) {
                    runCatching { device.close() }
                    main.post {
                        if (gen != generation || !started) return@post
                        closeAll()
                        onError?.invoke()
                        scheduleRetry()
                    }
                }
            }, h)
        } catch (_: Exception) {
            closeAll()
            scheduleRetry()
        }
    }

    private fun configure(device: CameraDevice, frames: ImageReader, size: Size, gen: Int, h: Handler) {
        val texture = surfaceTexture
        if (texture == null) { closeAll(); scheduleRetry(); return }
        bufferSize = size
        applyTransform()
        texture.setDefaultBufferSize(size.width, size.height)
        val surface = Surface(texture)
        previewSurface = surface
        val surfaces = listOf(surface, frames.surface)
        try {
            @Suppress("DEPRECATION")
            device.createCaptureSession(surfaces, object : CameraCaptureSession.StateCallback() {
                override fun onConfigured(s: CameraCaptureSession) {
                    main.post {
                        if (gen != generation || !started) { runCatching { s.close() }; return@post }
                        session = s
                        applyTransform()
                        try {
                            val request = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                                surfaces.forEach { addTarget(it) }
                                set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE)
                            }.build()
                            s.setRepeatingRequest(request, null, h)
                        } catch (_: Exception) {
                            closeAll()
                            onError?.invoke()
                            scheduleRetry()
                        }
                    }
                }

                override fun onConfigureFailed(s: CameraCaptureSession) {
                    main.post {
                        if (gen != generation || !started) return@post
                        closeAll()
                        onError?.invoke()
                        scheduleRetry()
                    }
                }
            }, h)
        } catch (_: Exception) {
            closeAll()
            scheduleRetry()
        }
    }

    private fun decodeFrame(r: ImageReader, gen: Int) {
        val image = r.acquireLatestImage() ?: return
        try {
            if (gen != generation || !started) return
            val dec = decoder ?: return
            val plane = image.planes[0]
            val bytes = ByteArray(plane.buffer.remaining()).also { plane.buffer.get(it) }
            val card = dec.decodeCard(bytes, image.width, image.height, plane.rowStride) ?: return
            if (gen != generation || !started) return
            val kind = dec.kindOf(card) ?: ScannerActivity.KIND_CONTACT
            main.post { if (gen == generation && started) onCode?.invoke(card, kind) }
        } finally {
            image.close()
        }
    }

    private fun unavailable() {
        started = false
        main.removeCallbacks(retry)
        onUnavailable?.invoke()
    }

    private fun scheduleRetry() {
        if (!started) return
        main.removeCallbacks(retry)
        main.postDelayed(retry, 1000L)
    }
}

/** Dims the preview around a rounded square so it is clear where to hold the other phone's code. */
@SuppressLint("ViewConstructor")
internal class ScanFrameView(context: Context, private val look: Look) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)

    init { importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO }

    override fun onDraw(canvas: Canvas) {
        val w = width.toFloat()
        val h = height.toFloat()
        if (w <= 0f || h <= 0f) return
        val side = minOf(w, h) * 0.64f
        val left = (w - side) / 2f
        val top = (h - side) / 2f
        val right = left + side
        val bottom = top + side
        paint.style = Paint.Style.FILL
        paint.color = 0x66000000
        canvas.drawRect(0f, 0f, w, top, paint)
        canvas.drawRect(0f, bottom, w, h, paint)
        canvas.drawRect(0f, top, left, bottom, paint)
        canvas.drawRect(right, top, w, bottom, paint)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = look.dp(3f)
        paint.color = 0xFFFFFFFF.toInt()
        val radius = look.dp(14f)
        canvas.drawRoundRect(left, top, right, bottom, radius, radius, paint)
    }
}
