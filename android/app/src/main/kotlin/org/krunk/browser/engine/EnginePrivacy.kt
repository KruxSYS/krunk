package org.krunk.browser.engine

import org.mozilla.geckoview.ContentBlocking

/**
 * The engine's own privacy features Krunk turns on (0.17.0), from Firefox: none of them needs a
 * list from Mozilla, so they work with Remote Settings off.
 *
 * - **Bounce-tracking protection:** sites that only ever bounce the user on and set storage lose
 *   it after a while unless the user interacted with them (GeckoView's own, on as in Firefox).
 * - **Query stripping** in normal and private tabs, with Krunk's own tracking-parameter list
 *   ([stripList], from `core::urlclean::engine_strip_list`), so the engine never needs Mozilla's.
 *   Off when the user turned off "Remove tracking parameters".
 * - **Fingerprinting protection** (canvas and similar randomised, Firefox's default targets) in
 *   private tabs always, in normal tabs at the Strict protection level.
 * - **Global Privacy Control** follows Krunk's setting (off by default, as on Windows).
 */
data class EnginePrivacy(
    val bounceTrackingMode: Int,
    val stripEnabled: Boolean,
    val stripPrivate: Boolean,
    val stripList: List<String>,
    val fingerprintingNormal: Boolean,
    val fingerprintingPrivate: Boolean,
    val globalPrivacyControl: Boolean,
) {
    companion object {
        fun from(
            stripTrackingParams: Boolean,
            strictProtection: Boolean,
            sendGpc: Boolean,
            stripList: List<String>,
        ): EnginePrivacy = EnginePrivacy(
            bounceTrackingMode = ContentBlocking.BounceTrackingProtectionMode.BOUNCE_TRACKING_PROTECTION_MODE_ENABLED,
            stripEnabled = stripTrackingParams,
            stripPrivate = stripTrackingParams,
            stripList = stripList,
            fingerprintingNormal = strictProtection,
            fingerprintingPrivate = true,
            globalPrivacyControl = sendGpc,
        )
    }
}
