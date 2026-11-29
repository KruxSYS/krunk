package org.krunk.browser.update

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AutoCheckRulesTest {
    private val now = 1_800_000_000_000L
    private val day = AutoCheckRules.INTERVAL_MS

    @Test
    fun settingOffIsNeverDue() {
        assertFalse(AutoCheckRules.isDue(enabled = false, lastSuccessMs = null, nowMs = now))
        assertFalse(AutoCheckRules.isDue(enabled = false, lastSuccessMs = now - 10 * day, nowMs = now))
    }

    @Test
    fun neverCheckedIsDue() {
        assertTrue(AutoCheckRules.isDue(enabled = true, lastSuccessMs = null, nowMs = now))
        assertTrue(AutoCheckRules.isDue(enabled = true, lastSuccessMs = 0, nowMs = now))
    }

    @Test
    fun lessThanADayIsNotDue() {
        assertFalse(AutoCheckRules.isDue(enabled = true, lastSuccessMs = now, nowMs = now))
        assertFalse(AutoCheckRules.isDue(enabled = true, lastSuccessMs = now - day + 1, nowMs = now))
    }

    @Test
    fun aDayOrMoreIsDue() {
        assertTrue(AutoCheckRules.isDue(enabled = true, lastSuccessMs = now - day, nowMs = now))
        assertTrue(AutoCheckRules.isDue(enabled = true, lastSuccessMs = now - 3 * day, nowMs = now))
    }

    @Test
    fun clockMovedBackIsDue() {
        assertTrue(AutoCheckRules.isDue(enabled = true, lastSuccessMs = now + 1000, nowMs = now))
    }

    @Test
    fun laterHidesThatVersionOnly() {
        assertTrue(AutoCheckRules.shouldNotify(offerVersionCode = 27, dismissedVersionCode = null))
        assertFalse(AutoCheckRules.shouldNotify(offerVersionCode = 27, dismissedVersionCode = 27))
        assertFalse(AutoCheckRules.shouldNotify(offerVersionCode = 26, dismissedVersionCode = 27))
        assertTrue(AutoCheckRules.shouldNotify(offerVersionCode = 28, dismissedVersionCode = 27))
    }
}
