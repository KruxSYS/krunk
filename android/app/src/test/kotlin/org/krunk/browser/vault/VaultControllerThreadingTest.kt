package org.krunk.browser.vault

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The app-switch ANR (0.16.2): what the main thread calls during app switches ([VaultController.onForeground],
 * [VaultController.onBackground], [VaultController.lock], ...) decides from the clock and flags alone and leaves
 * every backend and key-store call to the worker; the vault still shows locked before anything draws.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class VaultControllerThreadingTest {
    /** Counts the backend calls; [onState] / [onUnlock] run inside the call (a lock arriving mid-call). */
    private class Counting(private val inner: FakeVaultBackend) : VaultBackend by inner {
        var calls = 0
        var onState: (() -> Unit)? = null
        var onUnlock: (() -> Unit)? = null

        override fun state(): VaultFileState {
            calls++
            onState?.let {
                onState = null
                it()
            }
            return inner.state()
        }

        override fun lock() {
            calls++
            inner.lock()
        }

        override fun autolockDue(now: Long, minutes: Int): Boolean {
            calls++
            return inner.autolockDue(now, minutes)
        }

        override fun unlock(password: ByteArray, now: Long) {
            calls++
            inner.unlock(password, now)
            onUnlock?.let {
                onUnlock = null
                it()
            }
        }
    }

    private val fake = FakeVaultBackend()
    private val backend = Counting(fake)
    private var keyChecks = 0
    private var keyPresent = false
    private var now = 1_000_000L
    private var lockMinutes = VaultController.DEFAULT_LOCK_MINUTES
    private var graceSeconds = VaultController.DEFAULT_BACKGROUND_GRACE_SECONDS

    /** The worker runs only when the test lets it ([runCurrent]): what is left is what ran on the caller. */
    private fun TestScope.controller(timerScope: CoroutineScope? = null) = VaultController(
        backend = backend,
        keyPresent = {
            keyChecks++
            keyPresent
        },
        prepareForNewVault = { keyPresent = true },
        deleteKey = { keyPresent = false },
        clock = { now },
        dispatcher = UnconfinedTestDispatcher(testScheduler),
        lockMinutes = { lockMinutes },
        backgroundGraceSeconds = { graceSeconds },
        timerScope = timerScope,
        worker = StandardTestDispatcher(testScheduler),
    )

    private fun TestScope.jobs() =
        CoroutineScope(backgroundScope.coroutineContext + StandardTestDispatcher(testScheduler))

    private fun TestScope.events(vault: VaultController): List<LockReason> {
        val seen = ArrayList<LockReason>()
        backgroundScope.launch(UnconfinedTestDispatcher(testScheduler)) { vault.lockEvents.collect { seen += it } }
        return seen
    }

    private fun TestScope.openVault(timerScope: CoroutineScope? = null): VaultController {
        val vault = controller(timerScope)
        runCurrent()
        return vault
    }

    private suspend fun VaultController.isClosedToTheApp() = try {
        use { it.search("") }
        false
    } catch (_: VaultFailure.Locked) {
        true
    }

    @Test
    fun appSwitchesNeverCallTheBackendOrTheKeyStoreOnTheCallingThread() = runTest {
        val vault = openVault()
        vault.create(PASSWORD)
        runCurrent()
        val before = backend.calls to keyChecks

        vault.onBackground()
        vault.onForeground()
        vault.onBackground()
        vault.onForeground()
        vault.lock()
        vault.recheckKey()
        vault.refreshLater()
        assertEquals(before, backend.calls to keyChecks)

        runCurrent()
        assertTrue(backend.calls > before.first)
        assertTrue(keyChecks > before.second)
        assertEquals(VaultFileState.LOCKED, fake.state())
    }

    @Test
    fun afterTheGraceTheVaultShowsLockedBeforeTheWorkerRuns() = runTest {
        val vault = openVault()
        val events = events(vault)
        vault.create(PASSWORD)
        vault.onBackground()
        now += 60_000

        vault.onForeground()
        // Decided on the calling thread: locked for the screens and the app at once ...
        assertEquals(VaultState.LOCKED, vault.state.value)
        assertTrue(vault.isClosedToTheApp())
        assertEquals(listOf(LockReason.BACKGROUND), events)
        // ... and in the backend once the worker has run.
        runCurrent()
        assertEquals(VaultFileState.LOCKED, fake.state())
        assertEquals(VaultState.LOCKED, vault.state.value)
        assertEquals(1, events.size)
    }

    @Test
    fun aGraceOfZeroLocksWhenLeaving() = runTest {
        graceSeconds = 0
        val vault = openVault()
        val events = events(vault)
        vault.create(PASSWORD)

        vault.onBackground()
        assertEquals(VaultState.LOCKED, vault.state.value)
        assertEquals(listOf(LockReason.BACKGROUND), events)
        runCurrent()
        assertEquals(VaultFileState.LOCKED, fake.state())

        // Back at once: still locked, and no second lock.
        vault.onForeground()
        runCurrent()
        assertEquals(VaultState.LOCKED, vault.state.value)
        assertEquals(1, events.size)
    }

    @Test
    fun withinTheGraceTheVaultStaysOpen() = runTest {
        val vault = openVault()
        vault.create(PASSWORD)
        vault.onBackground()
        now += 59_999
        vault.onForeground()
        runCurrent()
        assertEquals(VaultState.UNLOCKED, vault.state.value)
        assertEquals("pw", vault.use { it.revealText(it.saveLogin("https://example.com/", "a", "pw", now)) })
    }

    @Test
    fun theLockTimerIsCheckedOnTheCallingThreadToo() = runTest {
        graceSeconds = 300
        lockMinutes = 1
        val vault = openVault()
        val events = events(vault)
        vault.create(PASSWORD)
        now += 40_000
        vault.onBackground()
        now += 20_000
        vault.onForeground()
        assertEquals(VaultState.LOCKED, vault.state.value)
        assertEquals(listOf(LockReason.TIMER), events)
        runCurrent()
        assertEquals(VaultFileState.LOCKED, fake.state())
    }

    @Test
    fun useCountsForTheTimerOnTheCallingThread() = runTest {
        lockMinutes = 1
        val vault = openVault()
        vault.create(PASSWORD)
        now += 50_000
        vault.use { it.search("") }
        now += 50_000
        vault.onForeground()
        runCurrent()
        assertEquals(VaultState.UNLOCKED, vault.state.value)
    }

    @Test
    fun aBurstOfStopStartStopLeavesNoStaleLock() = runTest {
        val vault = openVault(jobs())
        val events = events(vault)
        vault.create(PASSWORD)
        runCurrent()

        repeat(10) {
            vault.onBackground()
            vault.onForeground()
        }
        vault.onBackground()
        now += 5
        vault.onForeground()
        runCurrent()
        // None of the graces scheduled by the burst ends in a lock.
        advanceTimeBy(180_000)
        assertEquals(VaultState.UNLOCKED, vault.state.value)
        assertTrue(events.isEmpty())

        // Away for good: exactly one lock when the last grace is over.
        vault.onBackground()
        advanceTimeBy(60_001)
        assertEquals(VaultState.LOCKED, vault.state.value)
        assertEquals(listOf(LockReason.BACKGROUND), events)
    }

    @Test
    fun aStateReadBeforeALockNeverReopensTheVault() = runTest {
        val vault = openVault()
        vault.create(PASSWORD)
        runCurrent()
        // The worker reads "unlocked" while, on the main thread, the app leaves with a grace of 0.
        graceSeconds = 0
        backend.onState = { vault.onBackground() }
        vault.refreshLater()
        runCurrent()
        assertEquals(VaultState.LOCKED, vault.state.value)
        assertEquals(VaultFileState.LOCKED, fake.state())
    }

    @Test
    fun aLockDuringTheUnlockEndsLocked() = runTest {
        graceSeconds = 0
        val vault = openVault()
        vault.create(PASSWORD)
        vault.lock()
        runCurrent()
        // The user leaves while the password is being checked.
        backend.onUnlock = { vault.onBackground() }
        val failed = try {
            vault.unlock(PASSWORD)
            false
        } catch (_: VaultFailure.Locked) {
            true
        }
        assertTrue(failed)
        runCurrent()
        assertEquals(VaultState.LOCKED, vault.state.value)
        assertEquals(VaultFileState.LOCKED, fake.state())
    }

    @Test
    fun anUnlockRightAfterAQueuedLockStaysOpen() = runTest {
        val vault = openVault()
        vault.create(PASSWORD)
        runCurrent()
        // "Lock now", then the password again before the worker got to the backend's lock.
        vault.lock()
        vault.unlock(PASSWORD)
        runCurrent()
        assertEquals(VaultState.UNLOCKED, vault.state.value)
        assertEquals(VaultFileState.UNLOCKED, fake.state())
    }

    @Test
    fun aLostKeyIsFoundByTheWorker() = runTest {
        controller().apply {
            create(PASSWORD)
            lock()
        }
        runCurrent()
        keyPresent = false
        // A new process: locked at once, key-lost once the worker asked the key store.
        val vault = controller()
        assertEquals(VaultState.LOCKED, vault.state.value)
        runCurrent()
        assertEquals(VaultState.KEY_LOST, vault.state.value)
        keyPresent = true
        vault.recheckKey()
        runCurrent()
        assertEquals(VaultState.LOCKED, vault.state.value)
    }

    private companion object {
        const val PASSWORD = "correct horse"
    }
}
