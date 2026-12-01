package org.krunk.browser.diag

import android.os.SystemClock
import android.util.Log

/**
 * How long the app's lifecycle callbacks take on the main thread, logged under [TAG]. Off in
 * release builds; debug and QA builds switch it on in `DebugHooks.onAppCreate`.
 */
object LifeTrace {
    const val TAG = "KrunkLife"

    @Volatile
    var on = false

    inline fun <T> timed(name: String, block: () -> T): T {
        if (!on) return block()
        val start = SystemClock.uptimeMillis()
        try {
            return block()
        } finally {
            Log.i(TAG, "$name ${SystemClock.uptimeMillis() - start} ms")
        }
    }

    fun note(text: String) {
        if (on) Log.i(TAG, text)
    }
}
