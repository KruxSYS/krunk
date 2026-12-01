package org.krunk.browser.tabs

import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/**
 * Writes what brings the tabs back after process death (0.16.2): the session, the closed tabs,
 * the tabs' engine states and the clean-exit flag. Callers (the main thread, at every app switch)
 * only hand over a snapshot; the store is written on [writer] (one at a time, in order with the
 * other rows written there).
 *
 * Requests that have not been written yet are merged, the newer value of each row winning, so a
 * burst of stop → start → stop costs one write and stores what the last request said. A clean
 * exit goes in **one** write together with the session it belongs to: a process killed in the
 * background never finds "clean" next to an older session, or the new session marked unclean.
 *
 * @param cleanKey the clean-exit flag's row ("0" while running, "1" after a clean exit)
 * @param write stores the rows in one transaction (blocking; the store's `kvSetMany`)
 * @param failed told about a write that failed (the rows are lost; the next request writes anew)
 */
class SessionWriter(
    private val scope: CoroutineScope,
    private val writer: CoroutineDispatcher,
    private val cleanKey: String,
    private val write: (List<Pair<String, String>>) -> Unit,
    private val failed: (Throwable) -> Unit,
) {
    /** One request: rows known now, and rows that are built on the writer (large JSON). */
    private class Batch(val rows: Map<String, () -> String>)

    private val pending = AtomicReference<Batch?>(null)

    /**
     * Stores the session rows: [rows] are written as they are, [built] are produced on the
     * writer (each producer must only read what it was given). [cleanExit] true/false also
     * sets the flag under [cleanKey] in the same write; null leaves it alone.
     */
    fun save(rows: Map<String, String>, built: Map<String, () -> String> = emptyMap(), cleanExit: Boolean? = null) {
        val all = LinkedHashMap<String, () -> String>()
        rows.forEach { (k, v) -> all[k] = { v } }
        all.putAll(built)
        if (cleanExit != null) {
            val flag = if (cleanExit) "1" else "0"
            all[cleanKey] = { flag }
        }
        submit(Batch(all))
    }

    /** Only the clean-exit flag (the app came back: a kill from now on is not a clean exit). */
    fun setCleanExit(clean: Boolean) = save(emptyMap(), cleanExit = clean)

    private fun submit(batch: Batch) {
        pending.getAndUpdate { old ->
            if (old == null) batch else Batch(LinkedHashMap(old.rows).apply { putAll(batch.rows) })
        }
        scope.launch(writer) { drain() }
    }

    /** Writes what is pending now; a later request's run finds nothing left and does nothing. */
    private fun drain() {
        val batch = pending.getAndSet(null) ?: return
        try {
            write(batch.rows.map { (k, v) -> k to v() })
        } catch (e: Exception) {
            failed(e)
        }
    }
}
