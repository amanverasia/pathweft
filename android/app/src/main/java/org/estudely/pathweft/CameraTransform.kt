package org.estudely.pathweft

import kotlin.math.max

/**
 * The 3x3 row-major matrix for TextureView.setTransform that shows the camera picture upright and
 * centre-cropped in a view of any shape.
 *
 * Camera2 already puts the sensor orientation into the SurfaceTexture's own transform, so in the
 * phone's natural position the content arrives upright and is only stretched to the view. The
 * content size on screen is therefore swapped only by the sensor orientation block:
 * sensor 90/270 -> cw = bufferHeight, ch = bufferWidth; sensor 0/180 -> cw = bufferWidth,
 * ch = bufferHeight. Only the display rotation has to be undone: turn R = (360 - displayRotation)
 * mod 360 clockwise (display 0 -> 0, 90 -> 270, 180 -> 180, 270 -> 90). The sensor orientation is
 * never part of the turn.
 *
 * p = scale * R * (contentPoint - contentCentre) + viewCentre,
 * contentPoint = viewPoint scaled by (cw/viewWidth, ch/viewHeight),
 * scale = max(viewWidth/turnedWidth, viewHeight/turnedHeight), turned sizes swapped for R 90/270.
 *
 * The emulator's fake camera scene is fixed to the device, so after a display rotation set through
 * settings it will look sideways in landscape although this maths is right for a real phone. Judge
 * portrait by eye (upright and undistorted) and landscape by the maths and the JVM tests.
 * The buffer itself is untouched: frames still decode from the whole image.
 */
internal fun cameraPreviewTransform(
    bufferWidth: Int,
    bufferHeight: Int,
    viewWidth: Int,
    viewHeight: Int,
    sensorOrientationDegrees: Int,
    displayRotationDegrees: Int,
): FloatArray {
    if (bufferWidth <= 0 || bufferHeight <= 0 || viewWidth <= 0 || viewHeight <= 0) {
        return floatArrayOf(1f, 0f, 0f, 0f, 1f, 0f, 0f, 0f, 1f)
    }
    val sensor = ((sensorOrientationDegrees % 360) + 360) % 360
    val contentWidth = (if (sensor == 90 || sensor == 270) bufferHeight else bufferWidth).toFloat()
    val contentHeight = (if (sensor == 90 || sensor == 270) bufferWidth else bufferHeight).toFloat()
    val turn = ((360 - displayRotationDegrees) % 360 + 360) % 360
    val turnedWidth = if (turn == 90 || turn == 270) contentHeight else contentWidth
    val turnedHeight = if (turn == 90 || turn == 270) contentWidth else contentHeight
    val scale = max(viewWidth / turnedWidth, viewHeight / turnedHeight)
    val acx = contentWidth / viewWidth
    val acy = contentHeight / viewHeight
    val cw = contentWidth
    val ch = contentHeight
    val vw = viewWidth.toFloat()
    val vh = viewHeight.toFloat()
    return when (turn) {
        90 -> floatArrayOf(
            0f, -scale * acy, vw / 2f + scale * ch / 2f,
            scale * acx, 0f, vh / 2f - scale * cw / 2f,
            0f, 0f, 1f,
        )
        180 -> floatArrayOf(
            -scale * acx, 0f, vw / 2f + scale * cw / 2f,
            0f, -scale * acy, vh / 2f + scale * ch / 2f,
            0f, 0f, 1f,
        )
        270 -> floatArrayOf(
            0f, scale * acy, vw / 2f - scale * ch / 2f,
            -scale * acx, 0f, vh / 2f + scale * cw / 2f,
            0f, 0f, 1f,
        )
        else -> floatArrayOf(
            scale * acx, 0f, vw / 2f - scale * cw / 2f,
            0f, scale * acy, vh / 2f - scale * ch / 2f,
            0f, 0f, 1f,
        )
    }
}
