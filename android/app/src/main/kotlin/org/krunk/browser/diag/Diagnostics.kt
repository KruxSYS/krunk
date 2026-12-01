package org.krunk.browser.diag

import android.os.StrictMode

/**
 * Main-thread diagnostics for debug and QA builds (0.16.2, the app-switch ANR): StrictMode's
 * thread policy (disk, network and slow calls on the main thread, logged under `StrictMode`
 * only), the [StallWatch] and [LifeTrace]. Release builds never call this.
 */
object Diagnostics {
    @Volatile
    private var started = false

    fun start() {
        if (started) return
        started = true
        StrictMode.setThreadPolicy(
            StrictMode.ThreadPolicy.Builder()
                .detectDiskReads()
                .detectDiskWrites()
                .detectNetwork()
                .detectCustomSlowCalls()
                .detectResourceMismatches()
                .detectUnbufferedIo()
                .penaltyLog()
                .build(),
        )
        LifeTrace.on = true
        StallWatch().start()
    }
}
