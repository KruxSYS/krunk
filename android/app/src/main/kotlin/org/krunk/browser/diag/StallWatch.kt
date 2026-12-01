package org.krunk.browser.diag

import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log

/**
 * Debug and QA builds only (started by their `DebugHooks.onAppCreate`; release builds never
 * start it): watches the main thread for stalls. A daemon thread posts a ping to the main looper
 * every [PERIOD_MS]; while a ping has waited longer than [thresholdMs] the main thread's stack is
 * sampled every [PERIOD_MS] and, when the ping finally runs, the stall is logged under [TAG]
 * with its length and the distinct stacks seen (`Log.w`: R8 keeps it in QA builds).
 */
class StallWatch(private val thresholdMs: Long = 200L) {
    private val main = Handler(Looper.getMainLooper())

    @Volatile
    private var pingAt = 0L

    @Volatile
    private var answered = true

    fun start() {
        val t = Thread(::loop, "KrunkStallWatch")
        t.isDaemon = true
        t.start()
        Log.i(TAG, "stall watch on (threshold $thresholdMs ms)")
    }

    private fun loop() {
        val mainThread = Looper.getMainLooper().thread
        val stacks = LinkedHashMap<String, Int>()
        while (true) {
            if (answered) {
                answered = false
                pingAt = SystemClock.uptimeMillis()
                main.postAtFrontOfQueue { onPing() }
                stacks.clear()
            } else if (SystemClock.uptimeMillis() - pingAt > thresholdMs) {
                val text = mainThread.stackTrace.take(MAX_FRAMES).joinToString("\n    at ")
                stacks[text] = (stacks[text] ?: 0) + 1
                pending = stacks.toMap()
            }
            try {
                Thread.sleep(PERIOD_MS)
            } catch (_: InterruptedException) {
                return
            }
        }
    }

    @Volatile
    private var pending: Map<String, Int> = emptyMap()

    private fun onPing() {
        val waited = SystemClock.uptimeMillis() - pingAt
        if (waited > thresholdMs) {
            val seen = pending
            Log.w(TAG, "main thread stalled $waited ms (${seen.size} distinct stacks)")
            seen.entries.sortedByDescending { it.value }.take(MAX_STACKS).forEach { (stack, n) ->
                Log.w(TAG, "  ${n}x sampled:\n    at $stack")
            }
        }
        pending = emptyMap()
        answered = true
    }

    companion object {
        const val TAG = "KrunkStall"
        private const val PERIOD_MS = 100L
        private const val MAX_FRAMES = 40
        private const val MAX_STACKS = 4
    }
}
