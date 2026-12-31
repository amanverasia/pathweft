package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.abs
import kotlin.math.hypot

class CameraPreviewTransformTest {
    private fun apply(m: FloatArray, x: Float, y: Float): Pair<Float, Float> =
        (m[0] * x + m[1] * y + m[2]) to (m[3] * x + m[4] * y + m[5])

    private fun contentSize(bufferW: Int, bufferH: Int, sensor: Int): Pair<Float, Float> =
        if (sensor == 90 || sensor == 270) bufferH.toFloat() to bufferW.toFloat()
        else bufferW.toFloat() to bufferH.toFloat()

    private fun checkCentredAndUniform(
        bufferW: Int, bufferH: Int, viewW: Int, viewH: Int, sensor: Int, display: Int,
    ): FloatArray {
        val m = cameraPreviewTransform(bufferW, bufferH, viewW, viewH, sensor, display)
        val cx = viewW / 2f
        val cy = viewH / 2f
        val (mx, my) = apply(m, cx, cy)
        assertEquals("centre x for sensor=$sensor display=$display", cx, mx, 0.01f)
        assertEquals("centre y for sensor=$sensor display=$display", cy, my, 0.01f)
        // A square in the upright content stays square: one content pixel right and one down map to
        // equal perpendicular lengths. Default view q maps to content q*(cw/vw, ch/vh).
        val (cw, ch) = contentSize(bufferW, bufferH, sensor)
        val qxStep = viewW / cw
        val qyStep = viewH / ch
        val (ox, oy) = apply(m, cx, cy)
        val (rx, ry) = apply(m, cx + qxStep, cy)
        val (bx, by) = apply(m, cx, cy + qyStep)
        val lenR = hypot(rx - ox, ry - oy)
        val lenB = hypot(bx - ox, by - oy)
        assertEquals("uniform scale sensor=$sensor display=$display", lenR, lenB, 0.002f)
        val dot = (rx - ox) * (bx - ox) + (ry - oy) * (by - oy)
        assertEquals("square stays square sensor=$sensor display=$display", 0f, dot, 0.01f)
        assertTrue("positive scale sensor=$sensor display=$display", lenR > 0f)
        return m
    }

    private fun contentRightAngleDegrees(
        m: FloatArray, viewW: Int, viewH: Int, contentW: Float,
    ): Float {
        val cx = viewW / 2f
        val cy = viewH / 2f
        val (ox, oy) = apply(m, cx, cy)
        val (rx, ry) = apply(m, cx + viewW / contentW, cy)
        return (Math.toDegrees(kotlin.math.atan2((ry - oy).toDouble(), (rx - ox).toDouble())).toFloat() + 360f) % 360f
    }

    private fun assertCoversView(m: FloatArray, viewW: Int, viewH: Int) {
        val corners = listOf(0f to 0f, viewW.toFloat() to 0f, 0f to viewH.toFloat(), viewW.toFloat() to viewH.toFloat())
            .map { (x, y) -> apply(m, x, y) }
        val minX = corners.minOf { it.first }
        val maxX = corners.maxOf { it.first }
        val minY = corners.minOf { it.second }
        val maxY = corners.maxOf { it.second }
        assertTrue("covers the view: x=$minX..$maxX y=$minY..$maxY",
            minX <= 0.01f && maxX >= viewW - 0.01f && minY <= 0.01f && maxY >= viewH - 0.01f)
    }

    @Test fun displayZeroGivesNoTurnForEverySensorOrientation() {
        for (sensor in listOf(0, 90, 180, 270)) {
            val m = checkCentredAndUniform(1280, 720, 1000, 600, sensor, 0)
            val (cw, _) = contentSize(1280, 720, sensor)
            assertEquals("sensor=$sensor display=0 is upright with no turn",
                0f, contentRightAngleDegrees(m, 1000, 600, cw), 0.1f)
            // With no turn, the content's right edge goes right and the transform is a diagonal scale.
            assertEquals(0f, m[1], 0.0001f)
            assertEquals(0f, m[3], 0.0001f)
        }
    }

    @Test fun portraitWideLowBoxIsUprightUndistortedAndCentreCropped() {
        // Scan tab box in portrait: wide and low, back camera sensor 90, display 0.
        val m = checkCentredAndUniform(1280, 720, 1000, 600, 90, 0)
        val (cw, ch) = contentSize(1280, 720, 90)
        assertEquals(720f, cw)
        assertEquals(1280f, ch)
        assertEquals(0f, contentRightAngleDegrees(m, 1000, 600, cw), 0.1f)
        assertCoversView(m, 1000, 600)
    }

    @Test fun portraitTallFullScreenIsUprightUndistortedAndCentreCropped() {
        val m = checkCentredAndUniform(1280, 720, 1080, 2280, 90, 0)
        val (cw, _) = contentSize(1280, 720, 90)
        assertEquals(0f, contentRightAngleDegrees(m, 1080, 2280, cw), 0.1f)
        assertCoversView(m, 1080, 2280)
    }

    @Test fun landscapeDisplayRotation90Turns270Clockwise() {
        for (sensor in listOf(0, 90, 180, 270)) {
            val m = checkCentredAndUniform(1280, 720, 2280, 1080, sensor, 90)
            val (cw, _) = contentSize(1280, 720, sensor)
            assertEquals("sensor=$sensor display=90", 270f, contentRightAngleDegrees(m, 2280, 1080, cw), 0.1f)
            assertCoversView(m, 2280, 1080)
        }
    }

    @Test fun reverseLandscapeDisplayRotation270Turns90Clockwise() {
        for (sensor in listOf(0, 90, 180, 270)) {
            val m = checkCentredAndUniform(1280, 720, 2280, 1080, sensor, 270)
            val (cw, _) = contentSize(1280, 720, sensor)
            assertEquals("sensor=$sensor display=270", 90f, contentRightAngleDegrees(m, 2280, 1080, cw), 0.1f)
            assertCoversView(m, 2280, 1080)
        }
    }

    @Test fun allFourDisplayRotationsGiveTheRightTurn() {
        val expected = mapOf(0 to 0f, 90 to 270f, 180 to 180f, 270 to 90f)
        for (sensor in listOf(0, 90, 180, 270)) {
            for ((display, turn) in expected) {
                val m = checkCentredAndUniform(1280, 720, 1080, 2280, sensor, display)
                val (cw, _) = contentSize(1280, 720, sensor)
                assertEquals("sensor=$sensor display=$display", turn,
                    contentRightAngleDegrees(m, 1080, 2280, cw), 0.1f)
            }
        }
    }

    @Test fun everyShapeAndRotationStaysCentredUniformAndCovered() {
        for (sensor in listOf(0, 90, 180, 270)) {
            for (display in listOf(0, 90, 180, 270)) {
                for ((w, h) in listOf(1000 to 600, 1080 to 2280, 2280 to 1080, 600 to 1000)) {
                    val m = checkCentredAndUniform(1280, 720, w, h, sensor, display)
                    val (cw, _) = contentSize(1280, 720, sensor)
                    val expectedTurn = ((360 - display) % 360).toFloat()
                    assertEquals("sensor=$sensor display=$display view=${w}x$h", expectedTurn,
                        contentRightAngleDegrees(m, w, h, cw), 0.1f)
                    assertCoversView(m, w, h)
                }
            }
        }
    }

    @Test fun zeroSizesGiveIdentity() {
        val m = cameraPreviewTransform(0, 0, 1000, 600, 90, 0)
        assertEquals(listOf(1f, 0f, 0f, 0f, 1f, 0f, 0f, 0f, 1f), m.toList())
    }
}
