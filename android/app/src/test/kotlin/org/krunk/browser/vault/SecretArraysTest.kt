package org.krunk.browser.vault

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.krunk.ffi.VaultKeyWrapper

/** Who wipes a secret's array, and when (`SecretBytes.kt`), on real threads and the real core. */
class SecretArraysTest {
    private val fake = FakeVaultBackend()

    private val controller = VaultController(
        backend = fake,
        keyPresent = { true },
        prepareForNewVault = {},
        deleteKey = {},
        clock = { 1_000_000L },
        dispatcher = Dispatchers.IO,
        lockMinutes = { VaultController.DEFAULT_LOCK_MINUTES },
        backgroundGraceSeconds = { VaultController.DEFAULT_BACKGROUND_GRACE_SECONDS },
        timerScope = null,
    )

    private fun text(a: ByteArray) = a.decodeToString()

    @Test
    fun theBytesAreWipedAfterSuccessAndAfterAnError() {
        var made: ByteArray? = null
        assertEquals(
            6,
            withSecret("pä🔑") {
                made = it
                assertEquals("pä🔑", text(it))
                it.size - 1
            },
        )
        assertTrue(listOf(made!!).allWiped())

        val boom = IllegalStateException("boom")
        val thrown = assertThrows(IllegalStateException::class.java) {
            withSecret("s3cret") {
                made = it
                throw boom
            }
        }
        assertSame(boom, thrown)
        assertTrue(listOf(made!!).allWiped())
    }

    @Test
    fun theBytesAreWipedWhenTheCoroutineIsCancelled() = runBlocking {
        var made: ByteArray? = null
        val inside = CompletableDeferred<Unit>()
        val job = launch(Dispatchers.Default) {
            withSecret("s3cret") {
                made = it
                inside.complete(Unit)
                CompletableDeferred<Unit>().await()
            }
        }
        inside.await()
        assertEquals("s3cret", text(made!!))
        job.cancelAndJoin()
        assertTrue(listOf(made!!).allWiped())
    }

    @Test
    fun aCancelledUnlockReadsThePasswordToTheEndBeforeItIsWiped() = runBlocking {
        withSecret(PASSWORD) { controller.create(it) }
        controller.lock()
        fake.secrets.clear()
        val deriving = CountDownLatch(1)
        val goOn = CountDownLatch(1)
        var readAfterCancel = ""
        fake.whileDeriving = {
            deriving.countDown()
            goOn.await(10, TimeUnit.SECONDS)
            readAfterCancel = text(fake.secrets.single())
        }
        var ended: Throwable? = null
        val job = launch(Dispatchers.Default) {
            try {
                withSecret(PASSWORD) { controller.unlock(it) }
            } catch (e: CancellationException) {
                ended = e
                throw e
            }
        }
        assertTrue(deriving.await(10, TimeUnit.SECONDS))
        job.cancel()
        Thread.sleep(50)
        assertFalse("waits for the call that still reads the array", job.isCompleted)
        assertEquals(PASSWORD, text(fake.secrets.single()))
        goOn.countDown()
        job.join()
        assertEquals("what the core saw after the cancellation", PASSWORD, readAfterCancel)
        assertTrue(ended is CancellationException)
        assertTrue(fake.secrets.allWiped())
    }

    @Test
    fun theControllerReadsAnArrayAndLeavesItToItsOwner() = runBlocking {
        val password = PASSWORD.encodeToByteArray()
        controller.create(password)
        controller.lock()
        controller.unlock(password)
        val next = "another password".encodeToByteArray()
        controller.changePassword(password, next)
        assertEquals("the sync screen uses it again after the unlock", PASSWORD, text(password))
        assertEquals("another password", text(next))
        controller.lock()
        // It kept no reference of its own either: a wiped array doesn't change the vault.
        password.fill(0)
        next.fill(0)
        withSecret("another password") { controller.unlock(it) }
        assertEquals(VaultState.UNLOCKED, controller.state.value)
    }

    /** The generated bindings and the real core: any text crosses as it is, both ways. */
    @Test
    fun passwordsCrossToTheRealCoreAndBack() {
        val dir = TemporaryFolder().apply { create() }
        try {
            val xor = object : VaultKeyWrapper {
                override fun protect(data: ByteArray) = ByteArray(data.size) { (data[it].toInt() xor 0x5A).toByte() }

                override fun unprotect(data: ByteArray) = protect(data)
            }
            val core: VaultBackend = FfiVaultBackend(dir.root, xor)
            val master = "Zugfahrt-über-Köln 🚆"
            val password = "пароль\"\\\n\u0000 密码 🔑"
            core.create(master, 1)
            val url = "https://bank.example/login"
            val id = core.saveLogin(url, "alice", password, 2)
            core.lock()
            assertThrows(VaultFailure.WrongPassword::class.java) { core.unlock("not it at all", 3) }
            core.unlock(master, 5_000)
            val shown = core.reveal(id)
            assertEquals(password, text(shown))
            assertEquals(SaveDecision.Unchanged, core.saveDecision(url, "alice", shown))
            assertTrue(withSecret("other") { core.saveDecision(url, "alice", it) } is SaveDecision.Update)
            withSecret("new one") { core.upsert(id, url, "alice", it, null, 6_000) }
            assertEquals("new one", core.revealText(id))
            assertEquals("kept when none is given", id, core.upsert(id, url, "alice b", null, "a note", 7_000))
            assertEquals("new one", core.revealText(id))
            core.changePassword(master, "another password")
            core.lock()
            core.unlock("another password", 8_000)
            assertEquals("new one", core.revealText(id))

            val bad = assertThrows(VaultFailure.InvalidEntry::class.java) {
                core.saveLogin(url, "alice", byteArrayOf(0x73, 0xFF.toByte()), 9_000)
            }
            assertEquals("the password is not valid text", bad.message)
        } finally {
            dir.delete()
        }
    }

    private companion object {
        const val PASSWORD = "correct horse"
    }
}
