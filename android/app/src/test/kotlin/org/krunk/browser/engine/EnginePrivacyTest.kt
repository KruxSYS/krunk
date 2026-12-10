package org.krunk.browser.engine

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mozilla.geckoview.ContentBlocking

class EnginePrivacyTest {
    private val list = listOf("fbclid", "utm_source")

    @Test
    fun defaultsTurnOnBounceProtectionStrippingAndPrivateFingerprinting() {
        val p = EnginePrivacy.from(
            stripTrackingParams = true,
            strictProtection = false,
            sendGpc = false,
            stripList = list,
        )
        assertEquals(
            ContentBlocking.BounceTrackingProtectionMode.BOUNCE_TRACKING_PROTECTION_MODE_ENABLED,
            p.bounceTrackingMode,
        )
        assertTrue(p.stripEnabled)
        assertTrue(p.stripPrivate)
        assertEquals(list, p.stripList)
        assertFalse("normal tabs only at Strict", p.fingerprintingNormal)
        assertTrue("private tabs always", p.fingerprintingPrivate)
        assertFalse("GPC follows the setting, off by default", p.globalPrivacyControl)
    }

    @Test
    fun strictLevelGpcAndTheStrippingSwitch() {
        val strict = EnginePrivacy.from(
            stripTrackingParams = true,
            strictProtection = true,
            sendGpc = true,
            stripList = list,
        )
        assertTrue(strict.fingerprintingNormal)
        assertTrue(strict.globalPrivacyControl)
        val noStrip = EnginePrivacy.from(
            stripTrackingParams = false,
            strictProtection = false,
            sendGpc = false,
            stripList = list,
        )
        assertFalse(noStrip.stripEnabled)
        assertFalse(noStrip.stripPrivate)
        // Bounce protection and private fingerprinting stay on whatever the switches say.
        assertEquals(
            ContentBlocking.BounceTrackingProtectionMode.BOUNCE_TRACKING_PROTECTION_MODE_ENABLED,
            noStrip.bounceTrackingMode,
        )
        assertTrue(noStrip.fingerprintingPrivate)
    }
}
