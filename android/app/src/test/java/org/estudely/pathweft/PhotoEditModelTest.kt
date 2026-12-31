package org.estudely.pathweft

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The pure geometry of the photo page: fitting, screen/photo mapping, crop limits, turns with crop, tiny pictures. */
class PhotoEditModelTest {
    private val eps = 1e-6

    private fun assertRect(expected: PhotoRect, actual: PhotoRect, delta: Double = 1e-6) {
        assertEquals(expected.left, actual.left, delta)
        assertEquals(expected.top, actual.top, delta)
        assertEquals(expected.right, actual.right, delta)
        assertEquals(expected.bottom, actual.bottom, delta)
    }

    @Test fun tallWideSquareAndTinyPicturesFitWithoutCropping() {
        // Tall 1080x2400 in a 1080x1500 area: fitted by height, centred left to right.
        val tall = PhotoGeometry.fit(1080.0, 2400.0, 1080.0, 1500.0)
        assertRect(PhotoRect(202.5, 0.0, 877.5, 1500.0), tall)
        assertEquals(1080.0 / 2400.0, tall.width / tall.height, eps)
        // Wide 10:1 in a square area: full width, short and centred vertically.
        val wide = PhotoGeometry.fit(1000.0, 100.0, 1000.0, 1000.0)
        assertRect(PhotoRect(0.0, 450.0, 1000.0, 550.0), wide)
        // Square in a tall area: centred vertically.
        val square = PhotoGeometry.fit(500.0, 500.0, 400.0, 800.0)
        assertRect(PhotoRect(0.0, 200.0, 400.0, 600.0), square)
        // Extreme 1:10 and 10:1, both orientations.
        assertRect(PhotoRect(475.0, 0.0, 525.0, 500.0), PhotoGeometry.fit(100.0, 1000.0, 1000.0, 500.0))
        assertRect(PhotoRect(0.0, 435.0, 300.0, 465.0), PhotoGeometry.fit(1000.0, 100.0, 300.0, 900.0))
        // Tiny 1x1 picture: scaled up to fill the free side, centred.
        assertRect(PhotoRect(0.0, 50.0, 100.0, 150.0), PhotoGeometry.fit(1.0, 1.0, 100.0, 200.0))
        // Degenerate sizes never divide by zero.
        assertRect(PhotoRect(0.0, 0.0, 0.0, 0.0), PhotoGeometry.fit(0.0, 10.0, 100.0, 100.0))
        assertRect(PhotoRect(0.0, 0.0, 0.0, 0.0), PhotoGeometry.fit(10.0, 10.0, 0.0, 100.0))
    }

    @Test fun screenAndPhotoCoordinatesMapBothWays() {
        val fit = PhotoGeometry.fit(1080.0, 2400.0, 1080.0, 1500.0)
        val centre = PhotoGeometry.viewToPhoto(540.0, 750.0, fit, 1080.0, 2400.0)
        assertEquals(540.0, centre.x, eps)
        assertEquals(1200.0, centre.y, eps)
        val topLeft = PhotoGeometry.viewToPhoto(fit.left, fit.top, fit, 1080.0, 2400.0)
        assertEquals(0.0, topLeft.x, eps)
        assertEquals(0.0, topLeft.y, eps)
        val bottomRight = PhotoGeometry.viewToPhoto(fit.right, fit.bottom, fit, 1080.0, 2400.0)
        assertEquals(1080.0, bottomRight.x, eps)
        assertEquals(2400.0, bottomRight.y, eps)
        // 1:10 photo in a wide area.
        val tallFit = PhotoGeometry.fit(100.0, 1000.0, 1000.0, 500.0)
        val mid = PhotoGeometry.viewToPhoto(500.0, 250.0, tallFit, 100.0, 1000.0)
        assertEquals(50.0, mid.x, eps)
        assertEquals(500.0, mid.y, eps)
        val back = PhotoGeometry.photoToView(mid.x, mid.y, tallFit, 100.0, 1000.0)
        assertEquals(500.0, back.x, eps)
        assertEquals(250.0, back.y, eps)
        val corner = PhotoGeometry.photoToView(100.0, 1000.0, tallFit, 100.0, 1000.0)
        assertEquals(525.0, corner.x, eps)
        assertEquals(500.0, corner.y, eps)
        // 10:1 photo in a tall area.
        val wideFit = PhotoGeometry.fit(1000.0, 100.0, 300.0, 900.0)
        val wideCorner = PhotoGeometry.viewToPhoto(300.0, 465.0, wideFit, 1000.0, 100.0)
        assertEquals(1000.0, wideCorner.x, eps)
        assertEquals(100.0, wideCorner.y, eps)
        // Points outside the photo stay outside (a drag can leave the frame).
        val outside = PhotoGeometry.viewToPhoto(fit.left - 10.0, fit.top - 20.0, fit, 1080.0, 2400.0)
        assertTrue(outside.x < 0.0 && outside.y < 0.0)
        // Degenerate fit is safe.
        val none = PhotoGeometry.viewToPhoto(10.0, 10.0, PhotoRect(0.0, 0.0, 0.0, 0.0), 100.0, 100.0)
        assertEquals(0.0, none.x, eps)
        assertEquals(0.0, none.y, eps)
    }

    @Test fun quarterTurnsMoveCropAndPointsTogether() {
        val rect = PhotoRect(10.0, 20.0, 40.0, 50.0)
        // Source 100x60 turned 90 clockwise is 60x100: (x, y) -> (60 - y, x).
        val once = PhotoGeometry.rotateRectClockwise(rect, 100.0, 60.0)
        assertRect(PhotoRect(10.0, 10.0, 40.0, 40.0), once)
        val point = PhotoGeometry.rotatePointClockwise(PhotoPoint(10.0, 20.0), 100.0, 60.0)
        assertEquals(40.0, point.x, eps)
        assertEquals(10.0, point.y, eps)
        // Four turns return the crop and the point exactly.
        var r = rect
        var w = 100.0
        var h = 60.0
        var p = PhotoPoint(17.0, 33.0)
        repeat(4) {
            r = PhotoGeometry.rotateRectClockwise(r, w, h)
            p = PhotoGeometry.rotatePointClockwise(p, w, h)
            val nw = h; h = w; w = nw
        }
        assertRect(rect, r)
        assertEquals(17.0, p.x, eps)
        assertEquals(33.0, p.y, eps)
        // Rotating the edit state keeps crop and turns in step, including 4 turns back to the start.
        val state = PhotoEditState(PhotoTransform(0, rect))
        var s = state
        repeat(4) { s = PhotoGeometry.rotateClockwise(s, 100, 60) }
        assertEquals(0, s.transform.normalizedTurns)
        assertRect(rect, s.transform.crop!!)
        val s1 = PhotoGeometry.rotateClockwise(state, 100, 60)
        assertEquals(1, s1.transform.normalizedTurns)
        assertRect(PhotoRect(10.0, 10.0, 40.0, 40.0), s1.transform.crop!!)
        val s2 = PhotoGeometry.rotateClockwise(s1, 100, 60)
        assertEquals(2, s2.transform.normalizedTurns)
        assertRect(PhotoRect(60.0, 10.0, 90.0, 40.0), s2.transform.crop!!)
        // No crop stays no crop and reports the turned size.
        val plain = PhotoGeometry.rotateClockwise(PhotoEditState(), 100, 60)
        assertEquals(null, plain.transform.crop)
        assertEquals(60.0 to 100.0, PhotoGeometry.rotatedSize(100.0, 60.0, 1))
        assertRect(PhotoRect(0.0, 0.0, 60.0, 100.0), PhotoGeometry.cropInBounds(plain, 100, 60))
        assertTrue(plain.hasEdits)
    }

    @Test fun rotateAndCropCombinedMapSourceToOutput() {
        // Source 400x300, crop (40,60)-(140,160) on the unturned photo.
        val state = PhotoEditState(PhotoTransform(0, PhotoRect(40.0, 60.0, 140.0, 160.0)))
        // Turn 0: output is the crop, straight.
        val p0 = PhotoRenderPlan.of(400, 300, state)
        assertEquals(100, p0.outWidth); assertEquals(100, p0.outHeight)
        val a0 = PhotoRenderPlan.mapPoint(p0, 40.0, 60.0)
        assertEquals(0.0, a0.x, eps); assertEquals(0.0, a0.y, eps)
        val b0 = PhotoRenderPlan.mapPoint(p0, 140.0, 160.0)
        assertEquals(100.0, b0.x, eps); assertEquals(100.0, b0.y, eps)
        // Turn 1: the crop moves to (140,40)-(240,140) on the 300x400 turned photo, still 100x100.
        val s1 = PhotoGeometry.rotateClockwise(state, 400, 300)
        val p1 = PhotoRenderPlan.of(400, 300, s1)
        assertEquals(100, p1.outWidth); assertEquals(100, p1.outHeight)
        // Source (40,60) turns to (240,40); minus crop origin (140,40) is (100,0).
        val a1 = PhotoRenderPlan.mapPoint(p1, 40.0, 60.0)
        assertEquals(100.0, a1.x, eps); assertEquals(0.0, a1.y, eps)
        // Source (140,160) turns to (140,140); minus crop origin is (0,100).
        val b1 = PhotoRenderPlan.mapPoint(p1, 140.0, 160.0)
        assertEquals(0.0, b1.x, eps); assertEquals(100.0, b1.y, eps)
    }

    @Test fun renderPlanTurnsAndCropOnNonSquareCrop() {
        // Source 400x300, crop 100x50 at (40,60)-(140,110).
        val state = PhotoEditState(PhotoTransform(0, PhotoRect(40.0, 60.0, 140.0, 110.0)))
        val p0 = PhotoRenderPlan.of(400, 300, state)
        assertEquals(100, p0.outWidth); assertEquals(50, p0.outHeight)
        // Turn 1: the 100x50 crop becomes a 50x100 crop at (190,40)-(240,140) on the 300x400 turned photo.
        val s1 = PhotoGeometry.rotateClockwise(state, 400, 300)
        assertRect(PhotoRect(190.0, 40.0, 240.0, 140.0), s1.transform.crop!!)
        val p1 = PhotoRenderPlan.of(400, 300, s1)
        assertEquals(50, p1.outWidth); assertEquals(100, p1.outHeight)
        // Map the source corners of the crop into the turned output.
        val src = listOf(PhotoPoint(40.0, 60.0), PhotoPoint(140.0, 110.0))
        val mapped = src.map { PhotoRenderPlan.mapPoint(p1, it.x, it.y) }
        val crop1 = s1.transform.crop!!
        val expected = src.map {
            val rx = 300.0 - it.y; val ry = it.x
            PhotoPoint(rx - crop1.left, ry - crop1.top)
        }
        for (i in src.indices) {
            assertEquals(expected[i].x, mapped[i].x, eps)
            assertEquals(expected[i].y, mapped[i].y, eps)
        }
        // Turn 2 and 3 swap the crop sides back and return; turn 4 is the original.
        val s2 = PhotoGeometry.rotateClockwise(s1, 400, 300)
        val p2 = PhotoRenderPlan.of(400, 300, s2)
        assertEquals(100, p2.outWidth); assertEquals(50, p2.outHeight)
        val s3 = PhotoGeometry.rotateClockwise(s2, 400, 300)
        val p3 = PhotoRenderPlan.of(400, 300, s3)
        assertEquals(50, p3.outWidth); assertEquals(100, p3.outHeight)
        val s4 = PhotoGeometry.rotateClockwise(s3, 400, 300)
        assertRect(PhotoRect(40.0, 60.0, 140.0, 110.0), s4.transform.crop!!)
    }

    @Test fun renderPlanExtremeAspectRatiosAndScale() {
        // 10x1000 photo, no crop: odd turns swap the output sides.
        val tall = PhotoEditState()
        val p0 = PhotoRenderPlan.of(10, 1000, tall)
        assertEquals(10, p0.outWidth); assertEquals(1000, p0.outHeight)
        val p1 = PhotoRenderPlan.of(10, 1000, PhotoEditState(PhotoTransform(1)))
        assertEquals(1000, p1.outWidth); assertEquals(10, p1.outHeight)
        val a = PhotoRenderPlan.mapPoint(p1, 0.0, 0.0)
        assertEquals(1000.0, a.x, eps); assertEquals(0.0, a.y, eps)
        val b = PhotoRenderPlan.mapPoint(p1, 10.0, 1000.0)
        assertEquals(0.0, b.x, eps); assertEquals(10.0, b.y, eps)
        val p2 = PhotoRenderPlan.of(1000, 10, PhotoEditState(PhotoTransform(1)))
        assertEquals(10, p2.outWidth); assertEquals(1000, p2.outHeight)
        // Scale 0.5 halves the output and the mapped points.
        val half = PhotoRenderPlan.of(10, 1000, PhotoEditState(), 0.5)
        assertEquals(5, half.outWidth); assertEquals(500, half.outHeight)
        val q = PhotoRenderPlan.mapPoint(half, 10.0, 1000.0)
        assertEquals(5.0, q.x, eps); assertEquals(500.0, q.y, eps)
        // Tiny 1x1 photo still yields at least one pixel at any scale.
        val tiny = PhotoRenderPlan.of(1, 1, PhotoEditState(), 0.1)
        assertEquals(1, tiny.outWidth); assertEquals(1, tiny.outHeight)
        // Fractional crop rounds the output size and never goes below one pixel.
        val frac = PhotoEditState(PhotoTransform(0, PhotoRect(0.0, 0.0, 50.6, 40.4)))
        val pf = PhotoRenderPlan.of(400, 400, frac)
        assertEquals(51, pf.outWidth); assertEquals(40, pf.outHeight)
        assertTrue(PhotoRenderPlan.of(100, 100, PhotoEditState(PhotoTransform(0, PhotoRect(0.0, 0.0, 0.0, 0.0)))).outWidth >= 1)
    }

    @Test fun freeCropDragStaysInsideAndNeverTooSmall() {
        val bounds = PhotoRect(0.0, 0.0, 100.0, 100.0)
        val start = PhotoRect(20.0, 20.0, 80.0, 80.0)
        val min = 32.0
        // Corner drags the two sides and stops at the bounds.
        assertRect(
            PhotoRect(10.0, 10.0, 80.0, 80.0),
            PhotoGeometry.dragCrop(start, bounds, CropHandle.TOP_LEFT, -10.0, -10.0, PhotoAspect.FREE, min),
        )
        val farOut = PhotoGeometry.dragCrop(start, bounds, CropHandle.TOP_LEFT, -500.0, -500.0, PhotoAspect.FREE, min)
        assertRect(PhotoRect(0.0, 0.0, 80.0, 80.0), farOut)
        // Dragging an edge inward stops at the smallest allowed side.
        val smallRight = PhotoGeometry.dragCrop(start, bounds, CropHandle.RIGHT, -500.0, 0.0, PhotoAspect.FREE, min)
        assertEquals(52.0, smallRight.right, eps)
        assertEquals(min, smallRight.width, eps)
        val smallTop = PhotoGeometry.dragCrop(start, bounds, CropHandle.TOP, 0.0, 500.0, PhotoAspect.FREE, min)
        assertEquals(48.0, smallTop.top, eps)
        assertEquals(start.bottom, smallTop.bottom, eps)
        // Dragging outward stops at the bounds, and an edge only moves its own side.
        val bigLeft = PhotoGeometry.dragCrop(start, bounds, CropHandle.LEFT, -500.0, 30.0, PhotoAspect.FREE, min)
        assertRect(PhotoRect(0.0, 20.0, 80.0, 80.0), bigLeft)
        val bigBottom = PhotoGeometry.dragCrop(start, bounds, CropHandle.BOTTOM, 10.0, 500.0, PhotoAspect.FREE, min)
        assertRect(PhotoRect(20.0, 20.0, 80.0, 100.0), bigBottom)
        // MOVE slides the whole frame and stops at the edges, keeping its size.
        val moved = PhotoGeometry.dragCrop(start, bounds, CropHandle.MOVE, 500.0, -500.0, PhotoAspect.FREE, min)
        assertEquals(60.0, moved.width, eps); assertEquals(60.0, moved.height, eps)
        assertRect(PhotoRect(40.0, 0.0, 100.0, 60.0), moved)
        // Offset bounds work the same way.
        val offset = PhotoRect(10.0, 20.0, 110.0, 120.0)
        val off = PhotoGeometry.dragCrop(
            PhotoRect(30.0, 40.0, 90.0, 100.0), offset, CropHandle.TOP_LEFT, -500.0, -500.0, PhotoAspect.FREE, min,
        )
        assertRect(PhotoRect(10.0, 20.0, 90.0, 100.0), off)
        // NONE changes nothing.
        assertRect(start, PhotoGeometry.dragCrop(start, bounds, CropHandle.NONE, 40.0, 40.0, PhotoAspect.FREE, min))
    }

    @Test fun squareCropStaysSquareInsideBounds() {
        val bounds = PhotoRect(0.0, 0.0, 100.0, 100.0)
        val start = PhotoRect(20.0, 20.0, 80.0, 80.0)
        val min = 32.0
        val handles = listOf(
            CropHandle.TOP_LEFT, CropHandle.TOP_RIGHT, CropHandle.BOTTOM_LEFT, CropHandle.BOTTOM_RIGHT,
            CropHandle.TOP, CropHandle.BOTTOM, CropHandle.LEFT, CropHandle.RIGHT, CropHandle.MOVE,
        )
        val deltas = listOf(-500.0 to -500.0, 500.0 to 500.0, 15.0 to 2.0, -13.0 to 40.0, 0.0 to -9.0)
        for (handle in handles) {
            for ((dx, dy) in deltas) {
                val r = PhotoGeometry.dragCrop(start, bounds, handle, dx, dy, PhotoAspect.SQUARE, min)
                assertEquals("square $handle $dx $dy", r.width, r.height, eps)
                assertTrue("min $handle $dx $dy", r.width >= min - eps && r.height >= min - eps)
                assertTrue(
                    "bounds $handle $dx $dy",
                    r.left >= bounds.left - eps && r.top >= bounds.top - eps &&
                        r.right <= bounds.right + eps && r.bottom <= bounds.bottom + eps,
                )
            }
        }
        // Corner grows from the opposite corner, clamped to the bounds.
        val grown = PhotoGeometry.dragCrop(start, bounds, CropHandle.BOTTOM_RIGHT, 500.0, 500.0, PhotoAspect.SQUARE, min)
        assertRect(PhotoRect(20.0, 20.0, 100.0, 100.0), grown)
        val shrunk = PhotoGeometry.dragCrop(start, bounds, CropHandle.BOTTOM_RIGHT, -500.0, -500.0, PhotoAspect.SQUARE, min)
        assertRect(PhotoRect(20.0, 20.0, 52.0, 52.0), shrunk)
        // Edge stays anchored on the opposite side and centred on the middle of the other axis.
        val edge = PhotoGeometry.dragCrop(start, bounds, CropHandle.RIGHT, 10.0, 0.0, PhotoAspect.SQUARE, min)
        assertRect(PhotoRect(20.0, 15.0, 90.0, 85.0), edge)
        val topEdge = PhotoGeometry.dragCrop(start, bounds, CropHandle.TOP, 0.0, -500.0, PhotoAspect.SQUARE, min)
        assertRect(PhotoRect(10.0, 0.0, 90.0, 80.0), topEdge)
        // Narrow bounds: a square still fits, bounded by the short side.
        val narrow = PhotoRect(10.0, 20.0, 110.0, 60.0) // 100x40, centred at y = 40
        val sq = PhotoGeometry.dragCrop(
            PhotoRect(30.0, 30.0, 50.0, 50.0), narrow, CropHandle.RIGHT, 500.0, 0.0, PhotoAspect.SQUARE, 20.0,
        )
        assertEquals(sq.width, sq.height, eps)
        assertEquals(40.0, sq.width, eps)
        assertRect(PhotoRect(30.0, 20.0, 70.0, 60.0), sq)
    }

    @Test fun tinyPicturesAndExtremeAspectRatiosCropSafely() {
        // A 1x1 photo cannot have a crop smaller than itself and never divides by zero.
        assertEquals(1.0, PhotoGeometry.minCropSide(1.0, 1.0), eps)
        assertEquals(1.0, PhotoGeometry.minCropSide(1.0, 10.0), eps)
        assertEquals(1.0, PhotoGeometry.minCropSide(10.0, 1.0), eps)
        val tinyBounds = PhotoRect(0.0, 0.0, 1.0, 1.0)
        val tiny = PhotoGeometry.dragCrop(
            tinyBounds, tinyBounds, CropHandle.TOP_LEFT, -50.0, 50.0, PhotoAspect.FREE, 1.0,
        )
        assertRect(tinyBounds, tiny)
        val tinySquare = PhotoGeometry.dragCrop(
            tinyBounds, tinyBounds, CropHandle.BOTTOM_RIGHT, 50.0, -50.0, PhotoAspect.SQUARE, 1.0,
        )
        assertRect(tinyBounds, tinySquare)
        // 1:10 photo: min side is the 1-pixel width, so horizontal moves stay inside and vertical moves work.
        val strip = PhotoRect(0.0, 0.0, 1.0, 10.0)
        val stripDrag = PhotoGeometry.dragCrop(
            strip, strip, CropHandle.TOP, 0.0, 3.0, PhotoAspect.FREE, PhotoGeometry.minCropSide(1.0, 10.0),
        )
        assertRect(PhotoRect(0.0, 3.0, 1.0, 10.0), stripDrag)
        // 10:1 photo.
        val bar = PhotoRect(0.0, 0.0, 10.0, 1.0)
        val barDrag = PhotoGeometry.dragCrop(
            bar, bar, CropHandle.LEFT, 2.0, 0.0, PhotoAspect.FREE, PhotoGeometry.minCropSide(10.0, 1.0),
        )
        assertRect(PhotoRect(2.0, 0.0, 10.0, 1.0), barDrag)
        // Normal min side: 5% of the short side, at least 32 px, never more than the photo.
        assertEquals(50.0, PhotoGeometry.minCropSide(1000.0, 1000.0), eps)
        assertEquals(32.0, PhotoGeometry.minCropSide(100.0, 100.0), eps)
        assertEquals(10.0, PhotoGeometry.minCropSide(100.0, 10.0), eps)
        assertEquals(2.0, PhotoGeometry.minCropSide(2.0, 2.0), eps)
        // clampCrop repairs out-of-bounds, inverted and too-small rectangles.
        val bounds = PhotoRect(0.0, 0.0, 100.0, 100.0)
        assertRect(
            PhotoRect(0.0, 0.0, 100.0, 100.0),
            PhotoGeometry.clampCrop(PhotoRect(-50.0, -50.0, 200.0, 200.0), bounds, 20.0),
        )
        val repaired = PhotoGeometry.clampCrop(PhotoRect(40.0, 40.0, 45.0, 45.0), bounds, 32.0)
        assertEquals(32.0, repaired.width, eps)
        assertEquals(32.0, repaired.height, eps)
        assertTrue(repaired.left >= 0.0 && repaired.right <= 100.0)
    }

    @Test fun cropHitTestFindsCornersEdgesFrameAndOutside() {
        val rect = PhotoRect(20.0, 30.0, 80.0, 90.0)
        val tol = 10.0
        assertEquals(CropHandle.TOP_LEFT, PhotoGeometry.hitCrop(rect, 21.0, 31.0, tol))
        assertEquals(CropHandle.TOP_RIGHT, PhotoGeometry.hitCrop(rect, 79.0, 31.0, tol))
        assertEquals(CropHandle.BOTTOM_LEFT, PhotoGeometry.hitCrop(rect, 21.0, 89.0, tol))
        assertEquals(CropHandle.BOTTOM_RIGHT, PhotoGeometry.hitCrop(rect, 79.0, 89.0, tol))
        assertEquals(CropHandle.TOP, PhotoGeometry.hitCrop(rect, 50.0, 28.0, tol))
        assertEquals(CropHandle.BOTTOM, PhotoGeometry.hitCrop(rect, 50.0, 92.0, tol))
        assertEquals(CropHandle.LEFT, PhotoGeometry.hitCrop(rect, 18.0, 60.0, tol))
        assertEquals(CropHandle.RIGHT, PhotoGeometry.hitCrop(rect, 82.0, 60.0, tol))
        assertEquals(CropHandle.MOVE, PhotoGeometry.hitCrop(rect, 50.0, 60.0, tol))
        assertEquals(CropHandle.NONE, PhotoGeometry.hitCrop(rect, 50.0, 10.0, tol))
        assertEquals(CropHandle.NONE, PhotoGeometry.hitCrop(rect, 5.0, 60.0, tol))
        // Just outside the tolerance is not a handle anymore.
        assertEquals(CropHandle.NONE, PhotoGeometry.hitCrop(rect, 20.0 - tol - 1.0, 30.0 - tol - 1.0, tol))
    }

    @Test fun outputToSourceUndoesTurnsCropAndFitMapping() {
        val sourceW = 400
        val sourceH = 300
        val baseRect = PhotoRect(40.0, 60.0, 140.0, 160.0)
        var state = PhotoEditState(PhotoTransform(0, baseRect))
        for (turn in 0..3) {
            val t = state.transform
            // Points inside the crop region map to output and back exactly.
            val crop = PhotoGeometry.cropInBounds(state, sourceW, sourceH)
            val inside = PhotoPoint((crop.left + crop.right) / 2.0, (crop.top + crop.bottom) / 2.0)
            // Use a source point known to be inside the transformed crop: find via inverse.
            val outputCentre = PhotoPoint(
                PhotoGeometry.editedSize(state, sourceW, sourceH).first / 2.0,
                PhotoGeometry.editedSize(state, sourceW, sourceH).second / 2.0,
            )
            val sourceCentre = PhotoGeometry.outputToSource(outputCentre, sourceW, sourceH, t)
            val back = PhotoGeometry.outputPoint(sourceCentre, sourceW, sourceH, t)
            assertEquals(outputCentre.x, back.x, 1e-6)
            assertEquals(outputCentre.y, back.y, 1e-6)
            // Every source corner of the image still maps to a finite output point and back.
            for (corner in listOf(
                PhotoPoint(0.0, 0.0), PhotoPoint(400.0, 0.0), PhotoPoint(0.0, 300.0), PhotoPoint(400.0, 300.0),
            )) {
                val out = PhotoGeometry.outputPoint(corner, sourceW, sourceH, t)
                val src = PhotoGeometry.outputToSource(out, sourceW, sourceH, t)
                assertEquals(corner.x, src.x, 1e-6)
                assertEquals(corner.y, src.y, 1e-6)
            }
            // Fit mapping for the view: matrix and viewToSource agree, including letterbox outside the photo.
            val (outW, outH) = PhotoGeometry.editedSize(state, sourceW, sourceH)
            val fit = PhotoGeometry.fit(outW.toDouble(), outH.toDouble(), 1000.0, 600.0)
            val values = PhotoGeometry.sourceToViewMatrix(sourceW, sourceH, t, outW.toDouble(), outH.toDouble(), fit)
            val vx = values[0] * sourceCentre.x + values[1] * sourceCentre.y + values[2]
            val vy = values[3] * sourceCentre.x + values[4] * sourceCentre.y + values[5]
            val mapped = PhotoGeometry.viewToSource(vx, vy, fit, outW.toDouble(), outH.toDouble(), t, sourceW, sourceH, false)
            assertEquals(sourceCentre.x, mapped.x, 1e-5)
            assertEquals(sourceCentre.y, mapped.y, 1e-5)
            val clamped = PhotoGeometry.viewToSource(
                fit.left - 100.0, fit.top - 100.0, fit, outW.toDouble(), outH.toDouble(), t, sourceW, sourceH, true,
            )
            val outCorner = PhotoGeometry.outputPoint(clamped, sourceW, sourceH, t)
            assertEquals(0.0, outCorner.x, 1e-5)
            assertEquals(0.0, outCorner.y, 1e-5)
            assertTrue(crop.width > 0.0 && inside.x > 0.0)
            state = PhotoGeometry.rotateClockwise(state, sourceW, sourceH)
        }
        // Extreme aspect ratios map their corners too.
        val tall = PhotoGeometry.sourceToViewMatrix(10, 1000, PhotoTransform(), 10.0, 1000.0,
            PhotoGeometry.fit(10.0, 1000.0, 100.0, 500.0))
        val tallFit = PhotoGeometry.fit(10.0, 1000.0, 100.0, 500.0)
        val br = PhotoGeometry.viewToSource(tallFit.right, tallFit.bottom, tallFit, 10.0, 1000.0,
            PhotoTransform(), 10, 1000, true)
        assertEquals(10.0, br.x, 1e-6)
        assertEquals(1000.0, br.y, 1e-6)
        assertEquals(0.0, tall[1], 1e-9)
        val wide = PhotoGeometry.sourceToViewMatrix(1000, 10, PhotoTransform(), 1000.0, 10.0,
            PhotoGeometry.fit(1000.0, 10.0, 500.0, 100.0))
        assertTrue(wide[0] > 0.0)
    }

    @Test fun operationListAndUndoHistoryWork() {
        val a = PhotoPoint(10.0, 20.0)
        val b = PhotoPoint(30.0, 40.0)
        val draw = PhotoOp.Draw(listOf(a, b), PhotoInk.RED, PhotoStrokeWidth.THICK)
        val text = PhotoOp.Text("Hello", a, PhotoInk.WHITE, 50.0)
        val hideBox = PhotoOp.HideBox(PhotoRect(1.0, 2.0, 30.0, 40.0))
        val hidePaint = PhotoOp.HidePaint(listOf(a), 12.0)
        var state = PhotoEditState()
        assertFalse(state.hasEdits)
        state = state.withOp(draw)
        state = state.withOp(text)
        state = state.withOp(hideBox)
        state = state.withOp(hidePaint)
        assertEquals(listOf<PhotoOp>(draw, text, hideBox, hidePaint), state.ops)
        assertTrue(state.hasEdits)
        // Replacing keeps the index and order; out-of-range is ignored.
        val replaced = state.withOpReplaced(1, text.copy(color = PhotoInk.BLUE, size = 70.0))
        assertEquals(4, replaced.ops.size)
        assertEquals((text.copy(color = PhotoInk.BLUE, size = 70.0)), replaced.ops[1])
        assertEquals(state, state.withOpReplaced(9, draw))
        assertEquals(state, state.withOpReplaced(-1, draw))
        // Transform changes leave the operation list in source coordinates untouched.
        val rotated = PhotoGeometry.rotateClockwise(state, 400, 300)
        assertEquals(state.ops, rotated.ops)
        val cropped = PhotoGeometry.withCrop(state, PhotoRect(10.0, 10.0, 100.0, 100.0), 400, 300)
        assertEquals(state.ops, cropped.ops)
        // History: every committed step is undoable, equal commits are ignored.
        var history = PhotoHistory()
        history = history.commit(PhotoEditState(PhotoTransform(1)))
        history = history.commit(history.current.withOp(draw))
        history = history.commit(history.current) // no change
        history = history.commit(history.current.withOp(text))
        assertTrue(history.canUndo)
        assertEquals(3, history.past.size)
        history = history.undo()
        assertEquals(listOf<PhotoOp>(draw), history.current.ops)
        history = history.undo()
        assertEquals(0, history.current.ops.size)
        assertEquals(1, history.current.transform.normalizedTurns)
        history = history.undo()
        assertEquals(PhotoEditState(), history.current)
        assertFalse(history.canUndo)
        history = history.undo()
        assertEquals(PhotoEditState(), history.current)
        // Reset clears ops and transform but is itself one undoable step.
        var full = PhotoHistory().commit(PhotoEditState(PhotoTransform(1), listOf(draw)))
        full = full.commit(full.current.withOp(text))
        assertTrue(full.canUndo)
        val afterReset = full.reset()
        assertEquals(PhotoEditState(), afterReset.current)
        assertTrue(afterReset.canUndo)
        assertEquals(full.current, afterReset.undo().current)
        assertEquals(PhotoHistory(), PhotoHistory().reset())
        // The history is bounded so long sessions stay small.
        var many = PhotoHistory()
        repeat(PhotoHistory.MAX_STEPS + 12) { i ->
            many = many.commit(PhotoEditState(PhotoTransform(i + 1)))
        }
        assertEquals(PhotoHistory.MAX_STEPS, many.past.size)
    }

    @Test fun hideBoxAndTextLimitsStayInsideThePhoto() {
        // Hide box from two arbitrary drag corners: normalised and clamped to the photo.
        val box = PhotoGeometry.hideBoxFrom(PhotoPoint(120.0, 90.0), PhotoPoint(-20.0, 40.0), 100.0, 80.0)!!
        assertRect(PhotoRect(0.0, 40.0, 100.0, 80.0), box)
        assertEquals(null, PhotoGeometry.hideBoxFrom(PhotoPoint(10.0, 10.0), PhotoPoint(10.0, 50.0), 100.0, 80.0))
        assertEquals(null, PhotoGeometry.hideBoxFrom(PhotoPoint(10.0, 10.0), PhotoPoint(10.4, 10.4), 100.0, 80.0))
        val normal = PhotoGeometry.hideBoxFrom(PhotoPoint(20.0, 30.0), PhotoPoint(70.0, 60.0), 100.0, 80.0)!!
        assertRect(PhotoRect(20.0, 30.0, 70.0, 60.0), normal)
        // Hide brush is wide, never wider than the long side, and positive for tiny photos.
        assertEquals(151.2, PhotoGeometry.hideBrushWidth(1080.0, 2400.0), 1e-6)
        assertEquals(84.0, PhotoGeometry.hideBrushWidth(2400.0, 600.0), 1e-6)
        assertEquals(1.0, PhotoGeometry.hideBrushWidth(1.0, 1.0), 1e-6)
        assertTrue(PhotoGeometry.hideBrushWidth(1000.0, 1000.0) >= 100.0)
        // Pen widths: two clear sizes that scale with the photo.
        val thin = PhotoGeometry.strokeWidthPx(PhotoStrokeWidth.THIN, 2400.0, 1080.0)
        val thick = PhotoGeometry.strokeWidthPx(PhotoStrokeWidth.THICK, 2400.0, 1080.0)
        assertTrue(thin >= 1.0 && thick > thin)
        assertTrue(PhotoGeometry.strokeWidthPx(PhotoStrokeWidth.THIN, 1.0, 1.0) >= 1.0)
        // Text size limits: tiny, extreme and normal photos.
        for ((w, h) in listOf(1.0 to 1.0, 1.0 to 10.0, 10.0 to 1.0, 1080.0 to 2400.0, 2400.0 to 600.0)) {
            val minS = PhotoGeometry.minTextSize(w, h)
            val maxS = PhotoGeometry.maxTextSize(w, h)
            val def = PhotoGeometry.defaultTextSize(w, h)
            assertTrue(minS >= 1.0 && maxS >= minS && def in minS..maxS)
            assertEquals(minS, PhotoGeometry.clampTextSize(0.0, w, h), 1e-9)
            assertEquals(maxS, PhotoGeometry.clampTextSize(1e9, w, h), 1e-9)
        }
        // Dragging a text anchor far outside the edited photo clamps it back inside the output.
        val state = PhotoEditState(PhotoTransform(1, PhotoRect(20.0, 30.0, 120.0, 130.0)))
        val (outW, outH) = PhotoGeometry.editedSize(state, 200, 150)
        val clamped = PhotoGeometry.clampTextAnchor(
            PhotoPoint(-1000.0, -1000.0), 200, 150, state.transform,
        )
        val out = PhotoGeometry.outputPoint(clamped, 200, 150, state.transform)
        assertTrue(out.x in -1e-6..outW + 1e-6 && out.y in -1e-6..outH + 1e-6)
        val clampedOther = PhotoGeometry.clampTextAnchor(
            PhotoPoint(5000.0, -5000.0), 200, 150, state.transform,
        )
        val outOther = PhotoGeometry.outputPoint(clampedOther, 200, 150, state.transform)
        assertEquals(outW.toDouble(), outOther.x, 1e-5)
        assertEquals(outH.toDouble(), outOther.y, 1e-5)
        // The whole text box stays inside the edited picture, for every turn and crop, including long lines.
        for (turn in 0..3) {
            val tf = PhotoTransform(turn, PhotoRect(20.0, 30.0, 170.0, 130.0))
            val (ow, oh) = PhotoGeometry.editedSize(PhotoEditState(tf), 200, 150)
            for ((at, hw, hh) in listOf(
                Triple(PhotoPoint(-500.0, -500.0), 30.0, 8.0),
                Triple(PhotoPoint(900.0, 900.0), 30.0, 8.0),
                Triple(PhotoPoint(50.0, 50.0), 500.0, 8.0),
            )) {
                val clampedAt = PhotoGeometry.clampTextBox(at, hw, hh, 200, 150, tf)
                val corners = listOf(-hw to -hh, hw to -hh, hw to hh, -hw to hh).map { (dx, dy) ->
                    PhotoGeometry.outputPoint(PhotoPoint(clampedAt.x + dx, clampedAt.y + dy), 200, 150, tf)
                }
                val minX = corners.minOf { it.x }; val maxX = corners.maxOf { it.x }
                val minY = corners.minOf { it.y }; val maxY = corners.maxOf { it.y }
                // Never lost outside: either inside the picture or centred when wider than the picture.
                if (maxX - minX <= ow + 1e-5) {
                    assertTrue("turn $turn x $minX $maxX", minX >= -1e-5 && maxX <= ow + 1e-5)
                } else {
                    assertEquals("turn $turn wide x", ow / 2.0, (minX + maxX) / 2.0, 1e-4)
                }
                if (maxY - minY <= oh + 1e-5) {
                    assertTrue("turn $turn y $minY $maxY", minY >= -1e-5 && maxY <= oh + 1e-5)
                } else {
                    assertEquals("turn $turn wide y", oh / 2.0, (minY + maxY) / 2.0, 1e-4)
                }
            }
        }
    }

    @Test fun aspectResetAndWithCropBehave() {
        val bounds = PhotoRect(0.0, 0.0, 100.0, 60.0)
        val square = PhotoGeometry.resetCrop(bounds, PhotoAspect.SQUARE)
        assertEquals(60.0, square.width, eps); assertEquals(60.0, square.height, eps)
        assertRect(PhotoRect(20.0, 0.0, 80.0, 60.0), square)
        assertRect(bounds, PhotoGeometry.resetCrop(bounds, PhotoAspect.FREE))
        // Switching to Square takes the largest square inside the current frame, keeping its centre.
        val wide = PhotoRect(10.0, 20.0, 90.0, 60.0) // 80x40, centre (50, 40)
        val toSq = PhotoGeometry.toSquare(wide, bounds, 32.0)
        assertRect(PhotoRect(30.0, 20.0, 70.0, 60.0), toSq)
        // Minimum side can force a larger square, still inside the bounds.
        val forced = PhotoGeometry.toSquare(PhotoRect(45.0, 10.0, 55.0, 20.0), bounds, 50.0)
        assertEquals(50.0, forced.width, eps); assertEquals(50.0, forced.height, eps)
        assertTrue(forced.left >= 0.0 && forced.right <= 100.0 && forced.top >= 0.0 && forced.bottom <= 60.0)
        // Done with the whole frame means no crop edit; a real crop is kept (clamped inside the turned photo).
        val whole = PhotoGeometry.withCrop(PhotoEditState(), bounds, 100, 60)
        assertEquals(null, whole.transform.crop)
        assertFalse(whole.hasEdits)
        val partial = PhotoGeometry.withCrop(PhotoEditState(), PhotoRect(10.0, 10.0, 50.0, 50.0), 100, 60)
        assertRect(PhotoRect(10.0, 10.0, 50.0, 50.0), partial.transform.crop!!)
        assertTrue(partial.hasEdits)
        val clamped = PhotoGeometry.withCrop(PhotoEditState(), PhotoRect(-20.0, -20.0, 200.0, 200.0), 100, 60)
        assertEquals(null, clamped.transform.crop)
        // A crop left out of bounds after a turn is clamped when read.
        val stale = PhotoEditState(PhotoTransform(1, PhotoRect(0.0, 0.0, 100.0, 100.0)))
        val safe = PhotoGeometry.cropInBounds(stale, 100, 60) // turned is 60x100
        assertRect(PhotoRect(0.0, 0.0, 60.0, 100.0), safe)
        // Edited size is the rounded crop size, at least 1.
        val size = PhotoGeometry.editedSize(partial, 100, 60)
        assertEquals(40 to 40, size)
        val tinySize = PhotoGeometry.editedSize(PhotoEditState(), 1, 1)
        assertEquals(1 to 1, tinySize)
        // A crop on a 10x10 photo cannot be smaller than its short side.
        val clampedTiny = PhotoGeometry.editedSize(
            PhotoEditState(PhotoTransform(0, PhotoRect(0.0, 0.0, 0.1, 0.1))), 10, 10,
        )
        assertEquals(10 to 10, clampedTiny)
        // Turns normalize for negative or large values.
        assertEquals(3, PhotoTransform(7).normalizedTurns)
        assertEquals(3, PhotoTransform(-1).normalizedTurns)
        // Reset clears the crop and turns.
        assertFalse(PhotoGeometry.reset(partial).hasEdits)
    }
}
