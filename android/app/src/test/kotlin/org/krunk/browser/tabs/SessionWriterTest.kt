package org.krunk.browser.tabs

import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The session writer of the app switches (0.16.2): snapshots handed over, written off the caller, in order. */
@OptIn(ExperimentalCoroutinesApi::class)
class SessionWriterTest {
    /** The rows as stored, and every write (one transaction each). */
    private val store = HashMap<String, String>()
    private val writes = ArrayList<Map<String, String>>()
    private val failures = ArrayList<Throwable>()
    private var failNext = false

    private fun TestScope.writer() = SessionWriter(
        scope = backgroundScope,
        writer = StandardTestDispatcher(testScheduler),
        cleanKey = CLEAN,
        write = { rows ->
            if (failNext) {
                failNext = false
                throw IllegalStateException("disk full")
            }
            writes += rows.toMap()
            store.putAll(rows)
        },
        failed = { failures += it },
    )

    private fun session(n: Int) = mapOf("session" to "s$n", "closed" to "c$n")

    @Test
    fun nothingIsWrittenOnTheCallingThread() = runTest {
        val w = writer()
        var built = 0
        w.save(
            session(1),
            mapOf(
                "states" to {
                    built++
                    "st1"
                },
            ),
            cleanExit = true,
        )
        assertTrue(writes.isEmpty())
        assertEquals(0, built)
        runCurrent()
        assertEquals(1, built)
    }

    @Test
    fun aCleanExitIsOneWriteWithItsSession() = runTest {
        val w = writer()
        w.save(session(1), mapOf("states" to { "st1" }), cleanExit = true)
        runCurrent()
        assertEquals(listOf(mapOf("session" to "s1", "closed" to "c1", "states" to "st1", CLEAN to "1")), writes)
    }

    @Test
    fun stopStartStopStoresWhatTheLastStopSaid() = runTest {
        val w = writer()
        w.save(session(1), cleanExit = true)
        w.setCleanExit(false)
        w.save(session(2), cleanExit = true)
        runCurrent()
        assertEquals(mapOf("session" to "s2", "closed" to "c2", CLEAN to "1"), store)
        // Merged: the burst cost one write.
        assertEquals(1, writes.size)
    }

    @Test
    fun backInFrontAfterAStopIsNotACleanExit() = runTest {
        val w = writer()
        w.save(session(1), cleanExit = true)
        runCurrent()
        w.setCleanExit(false)
        runCurrent()
        assertEquals("0", store[CLEAN])
        assertEquals("s1", store["session"])
        // Stop and start before the writer runs: the start wins.
        w.save(session(2), cleanExit = true)
        w.setCleanExit(false)
        runCurrent()
        assertEquals("0", store[CLEAN])
        assertEquals("s2", store["session"])
    }

    @Test
    fun writesKeepTheirOrderAcrossRuns() = runTest {
        val w = writer()
        for (i in 1..5) {
            w.save(session(i))
            if (i % 2 == 0) runCurrent()
        }
        runCurrent()
        assertEquals(listOf("s2", "s4", "s5"), writes.map { it["session"] })
        assertEquals("s5", store["session"])
    }

    @Test
    fun aFailedWriteIsReportedAndTheNextOneStillGoes() = runTest {
        val w = writer()
        failNext = true
        w.save(session(1), cleanExit = true)
        runCurrent()
        assertEquals(1, failures.size)
        assertTrue(store.isEmpty())
        w.save(session(2), cleanExit = true)
        runCurrent()
        assertEquals("s2", store["session"])
        assertEquals("1", store[CLEAN])
    }

    private companion object {
        const val CLEAN = "android.clean_exit"
    }
}
