package org.krunk.browser

import android.content.Context
import org.krunk.browser.core.KrunkCore
import org.krunk.browser.engine.GeckoEngine

/**
 * QA builds (release code, lower versionCode) have no debug commands, like release builds; they
 * do run the main-thread diagnostics (StrictMode log, stall watch, lifecycle timings: 0.16.2).
 */
object DebugHooks {
    @Suppress("UNUSED_PARAMETER")
    fun install(context: Context, engine: GeckoEngine, core: KrunkCore) = Unit

    @Suppress("UNUSED_PARAMETER")
    fun onAppCreate(context: Context) = org.krunk.browser.diag.Diagnostics.start()
}
