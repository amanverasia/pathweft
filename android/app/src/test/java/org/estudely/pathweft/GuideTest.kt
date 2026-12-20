package org.estudely.pathweft

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class GuideTest {
    @Test fun onlyAfterAgreementAndUntilFinishedOrSkipped() {
        assertFalse(Guide.shouldShow(termsAgreed = false, seen = false))
        assertFalse(Guide.shouldShow(termsAgreed = false, seen = true))
        assertTrue(Guide.shouldShow(termsAgreed = true, seen = false))
        assertFalse(Guide.shouldShow(termsAgreed = true, seen = true))
    }
}
