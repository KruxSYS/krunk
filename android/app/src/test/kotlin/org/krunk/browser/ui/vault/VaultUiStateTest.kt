package org.krunk.browser.ui.vault

import kotlin.coroutines.EmptyCoroutineContext
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.krunk.browser.R
import org.krunk.browser.vault.BioAvailability
import org.krunk.browser.vault.BioOffReason
import org.krunk.browser.vault.LockReason
import org.krunk.browser.vault.VaultBackend
import org.krunk.browser.vault.VaultFailure
import org.krunk.browser.vault.VaultState
import org.krunk.browser.vault.allWiped
import org.krunk.browser.vault.saveLogin

@OptIn(ExperimentalCoroutinesApi::class)
class VaultUiStateTest {
    private class Fixture(val port: PreviewVaultPort, val holder: VaultUiState) {
        val model get() = holder.model.value
        val entry get() = model.dialog as? VaultDialog.Entry
        val editor get() = model.dialog as? VaultDialog.Editor
    }

    /** A port and a holder on the test's clock; nothing takes real time. */
    private fun TestScope.fixture(): Fixture {
        val port =
            PreviewVaultPort(clock = { testScheduler.currentTime }, workContext = EmptyCoroutineContext, deriveMs = 0)
        val holder = VaultUiState(port, backgroundScope, clock = { testScheduler.currentTime })
        runCurrent()
        return Fixture(port, holder)
    }

    /** An open vault with two logins. */
    private fun TestScope.opened(): Fixture {
        val f = fixture()
        f.holder.create(PASSWORD, PASSWORD)
        runCurrent()
        for ((site, user) in listOf("https://example.com" to "ada", "https://krunk.test" to "grace")) {
            f.holder.add()
            f.holder.save(site, user, "s3cret-$user", "")
            runCurrent()
        }
        f.holder.noticeShown()
        return f
    }

    // ----- create -----

    @Test
    fun aTooShortPasswordIsRefusedBeforeTheVaultIsAsked() = runTest {
        val f = fixture()
        f.holder.create("short", "short")
        runCurrent()
        assertEquals(VaultText(R.string.vault_error_too_short, 8), f.model.createError)
        assertEquals(VaultState.NONE, f.model.vault)
    }

    @Test
    fun twoDifferentPasswordsAreRefused() = runTest {
        val f = fixture()
        f.holder.create(PASSWORD, PASSWORD + "x")
        runCurrent()
        assertEquals(VaultText(R.string.vault_error_mismatch), f.model.createError)
        assertEquals(VaultState.NONE, f.port.state.value)
        // Typing again takes the error away.
        f.holder.repeatPassword.deleteBackward()
        assertNull(f.model.createError)
        // In the same moment as the button: the error is about what stands there now, and stays.
        f.holder.repeatPassword.insert("y")
        f.holder.create()
        runCurrent()
        assertEquals(VaultText(R.string.vault_error_mismatch), f.model.createError)
    }

    @Test
    fun aGoodPasswordCreatesAnOpenEmptyVault() = runTest {
        val f = fixture()
        f.holder.create(PASSWORD, PASSWORD)
        runCurrent()
        assertEquals(VaultState.UNLOCKED, f.model.vault)
        assertNull(f.model.createError)
        assertFalse(f.model.busy)
        assertTrue(f.model.loaded)
        assertTrue(f.model.items.isEmpty())
    }

    @Test
    fun aNewVaultOffersFingerprintUnlockAndYesSwitchesItOn() = runTest {
        val f = fixture()
        f.holder.create(PASSWORD, PASSWORD)
        runCurrent()
        assertEquals(VaultDialog.OfferBiometric, f.model.dialog)
        f.holder.acceptBiometricOffer { f.port.biometric.enableNow() }
        runCurrent()
        assertNull(f.model.dialog)
        assertTrue(f.port.biometric.enabled.value)
    }

    @Test
    fun noFingerprintOfferWithoutAUsableSensor() = runTest {
        val f = fixture()
        f.port.biometric.available = BioAvailability.NONE_ENROLLED
        f.holder.create(PASSWORD, PASSWORD)
        runCurrent()
        assertEquals(VaultState.UNLOCKED, f.model.vault)
        assertNull(f.model.dialog)
    }

    // ----- unlock -----

    @Test
    fun aWrongPasswordIsSaidAndTheVaultStaysLocked() = runTest {
        val f = opened()
        f.holder.lockNow()
        runCurrent()
        f.holder.unlock.submit("not it")
        runCurrent()
        val unlock = f.holder.unlock.model.value
        assertEquals(VaultText(R.string.vault_error_wrong_password), unlock.error)
        assertEquals(0, unlock.waitSeconds)
        assertFalse(unlock.busy)
        assertEquals(VaultState.LOCKED, f.model.vault)
    }

    @Test
    fun afterRepeatedFailuresTheWaitIsCountedDownAndBlocksAttempts() = runTest {
        val f = opened()
        f.holder.lockNow()
        runCurrent()
        repeat(3) {
            f.holder.unlock.submit("not it")
            runCurrent()
        }
        fun unlock() = f.holder.unlock.model.value
        assertEquals(5, unlock().waitSeconds)
        assertEquals(VaultText(R.string.vault_error_rate_limited, 5), unlock().waitText)
        assertFalse(unlock().canSubmit)

        // The right password does not get through while waiting.
        f.holder.unlock.submit(PASSWORD)
        runCurrent()
        assertEquals(VaultState.LOCKED, f.model.vault)

        advanceTimeBy(1_000)
        runCurrent()
        assertEquals(VaultText(R.string.vault_error_rate_limited, 4), unlock().waitText)
        advanceTimeBy(3_500)
        runCurrent()
        assertEquals(1, unlock().waitSeconds)
        advanceTimeBy(500)
        runCurrent()
        assertNull(unlock().waitText)
        assertTrue(unlock().canSubmit)

        f.holder.unlock.submit(PASSWORD)
        runCurrent()
        assertEquals(VaultState.UNLOCKED, f.model.vault)
        assertEquals(2, f.model.items.size)
    }

    @Test
    fun aRateLimitFromTheVaultShowsOnlyTheCountdown() = runTest {
        val f = opened()
        f.holder.lockNow()
        runCurrent()
        repeat(3) {
            f.holder.unlock.submit("not it")
            runCurrent()
        }
        // A second form (the dialog over a page) opened during the wait starts counting at once.
        val dialog = UnlockUiState(f.port, backgroundScope)
        runCurrent()
        assertEquals(5, dialog.model.value.waitSeconds)
        assertNull(dialog.model.value.error)
    }

    @Test
    fun aLostKeyIsSaidAtUnlock() = runTest {
        val f = opened()
        f.holder.lockNow()
        runCurrent()
        val unlock = UnlockUiState(f.port, backgroundScope)
        f.port.keyLost = true
        // The form was open before the state changed.
        unlock.submit(PASSWORD)
        runCurrent()
        assertEquals(VaultText(R.string.vault_error_key_lost), unlock.model.value.error)
    }

    @Test
    fun theFingerprintButtonIsOfferedOnlyWhenSwitchedOnAndUsable() = runTest {
        val f = opened()
        fun unlock() = f.holder.unlock.model.value
        assertFalse(unlock().biometricOffered)
        f.port.biometric.enableNow()
        runCurrent()
        assertTrue(unlock().biometricOffered)

        f.holder.lockNow()
        runCurrent()
        f.port.biometric.nextResult = BioUnlockOutcome.FAILED
        f.holder.unlock.biometric { f.port.biometric.unlockNow() }
        runCurrent()
        assertEquals(VaultText(R.string.vault_bio_failed), unlock().error)
        assertEquals(VaultState.LOCKED, f.model.vault)

        f.port.biometric.nextResult = BioUnlockOutcome.CANCELLED
        f.holder.unlock.biometric { f.port.biometric.unlockNow() }
        runCurrent()
        assertNull(unlock().error)

        f.port.biometric.nextResult = BioUnlockOutcome.UNLOCKED
        f.holder.unlock.biometric { f.port.biometric.unlockNow() }
        runCurrent()
        assertEquals(VaultState.UNLOCKED, f.model.vault)
    }

    @Test
    fun aSwitchedOffFingerprintUnlockIsExplainedOnTheForm() = runTest {
        val f = opened()
        f.port.biometric.enableNow()
        f.holder.askChangePassword()
        f.holder.changePassword(PASSWORD, "another password", "another password")
        runCurrent()
        val unlock = f.holder.unlock.model.value
        assertFalse(unlock.biometricOffered)
        assertEquals(BioOffReason.PASSWORD_CHANGED, unlock.offReason)
        assertEquals(VaultText(R.string.vault_bio_off_password), bioOffText(unlock.offReason))
    }

    // ----- list and search -----

    @Test
    fun theListIsAsTheVaultReturnsItAndSearchNarrowsIt() = runTest {
        val f = opened()
        assertEquals(listOf("https://example.com", "https://krunk.test"), f.model.items.map { it.origin })
        f.holder.setQuery("  KRUNK ")
        runCurrent()
        assertEquals(listOf("grace"), f.model.items.map { it.username })
        f.holder.setQuery("nothing like it")
        runCurrent()
        assertTrue(f.model.items.isEmpty())
        assertTrue(f.model.loaded)
        f.holder.setQuery("")
        runCurrent()
        assertEquals(2, f.model.items.size)
    }

    @Test
    fun aFailingListIsSaidAndNotMistakenForAnEmptyVault() = runTest {
        val f = opened()
        f.port.backend.failNext = VaultFailure.Corrupt("test")
        f.holder.refresh()
        runCurrent()
        assertEquals(VaultText(R.string.vault_error_corrupt), f.model.notice)
        assertEquals(2, f.model.items.size)
    }

    // ----- reveal -----

    @Test
    fun aPasswordIsFetchedOnlyOnShowAndHidesItselfAfterThirtySeconds() = runTest {
        val f = opened()
        f.holder.open(f.model.items.first().id)
        runCurrent()
        assertEquals("ada", f.entry?.detail?.username)
        assertNull(f.entry?.revealed)
        assertEquals(0, f.port.backend.reveals)

        f.holder.reveal()
        runCurrent()
        assertEquals("s3cret-ada", f.entry?.revealed?.drawn())
        assertEquals(1, f.port.backend.reveals)

        advanceTimeBy(VaultUiState.REVEAL_MS - 1)
        runCurrent()
        assertNotNull(f.entry?.revealed)
        advanceTimeBy(1)
        runCurrent()
        assertNotNull(f.entry)
        assertNull(f.entry?.revealed)
    }

    @Test
    fun hideAndLeavingTakeTheRevealedPasswordAway() = runTest {
        val f = opened()
        f.holder.open(f.model.items.first().id)
        runCurrent()
        f.holder.reveal()
        runCurrent()
        f.holder.hide()
        assertNull(f.entry?.revealed)

        f.holder.reveal()
        runCurrent()
        assertNotNull(f.entry?.revealed)
        f.holder.clearSecrets()
        assertNull(f.model.dialog)
        assertTrue(f.model.items.isEmpty())
    }

    /** Every way a shown password goes: its array is zero in the same call. */
    @Test
    fun aShownPasswordIsWipedHoweverItGoes() = runTest {
        val f = opened()
        val id = f.model.items.first().id
        fun show(): Secret {
            f.holder.open(id)
            runCurrent()
            f.holder.reveal()
            runCurrent()
            return checkNotNull(f.entry?.revealed).also { assertEquals("s3cret-ada", it.drawn()) }
        }
        val ways = mapOf<String, () -> Unit>(
            "Hide" to f.holder::hide,
            "close" to f.holder::dismissDialog,
            "edit" to f.holder::edit,
            "ask to delete" to { f.holder.askDelete() },
            "opened again" to {
                f.holder.open(id)
                runCurrent()
            },
            "leave" to f.holder::clearSecrets,
            "30 s" to { advanceTimeBy(VaultUiState.REVEAL_MS + 1) },
            "lock" to {
                f.port.lock(LockReason.TIMER)
                runCurrent()
            },
        )
        for ((way, go) in ways) {
            val secret = show()
            go()
            assertTrue(way, secret.isWiped())
            assertEquals(way, "", secret.drawn())
        }
    }

    @Test
    fun twoTapsOnShowLeaveOnePasswordAndNoneUnwiped() = runTest {
        val f = opened()
        f.holder.open(f.model.items.first().id)
        runCurrent()
        f.holder.reveal()
        f.holder.reveal()
        val seen = mutableListOf<Secret>()
        backgroundScope.launch(UnconfinedTestDispatcher(testScheduler)) {
            f.holder.model.collect { m -> (m.dialog as? VaultDialog.Entry)?.revealed?.let(seen::add) }
        }
        runCurrent()
        assertEquals(2, seen.distinct().size)
        assertTrue(seen.first().isWiped())
        assertEquals("s3cret-ada", f.entry?.revealed?.drawn())
        f.holder.hide()
        assertTrue(seen.all { it.isWiped() })
    }

    @Test
    fun aLockClearsTheRevealedPasswordTheOpenEntryAndTheSearch() = runTest {
        val f = opened()
        f.holder.setQuery("example")
        f.holder.open(f.model.items.first().id)
        runCurrent()
        f.holder.reveal()
        runCurrent()
        assertNotNull(f.entry?.revealed)

        f.port.lock(LockReason.BACKGROUND)
        runCurrent()
        assertEquals(VaultState.LOCKED, f.model.vault)
        assertNull(f.model.dialog)
        assertEquals("", f.model.query)
        assertTrue(f.model.items.isEmpty())
    }

    @Test
    fun aLockClosesAnOpenEditor() = runTest {
        val f = opened()
        f.holder.add()
        assertNotNull(f.editor)
        f.port.lock(LockReason.TIMER)
        runCurrent()
        assertNull(f.model.dialog)
        assertEquals(VaultText(R.string.vault_locked_timer), f.model.notice)
        // Nothing opens while locked.
        f.holder.add()
        f.holder.askChangePassword()
        f.holder.openSettings()
        assertNull(f.model.dialog)
    }

    @Test
    fun aPasswordThatArrivesAfterTheLockIsDropped() = runTest {
        val f = opened()
        f.holder.open(f.model.items.first().id)
        runCurrent()
        f.holder.reveal()
        // The lock comes before the reveal's coroutine ran.
        f.port.lock(LockReason.MANUAL)
        runCurrent()
        assertNull(f.model.dialog)
        assertEquals(0, f.port.backend.reveals)
    }

    @Test
    fun copyingFetchesThePasswordWithoutShowingIt() = runTest {
        val f = opened()
        f.holder.open(f.model.items.last().id)
        runCurrent()
        var copied: String? = null
        f.holder.withPassword { copied = it }
        runCurrent()
        assertEquals("s3cret-grace", copied)
        assertNull(f.entry?.revealed)
    }

    // ----- arrays -----

    /** Every way a password goes through the holder, ending well and badly: no array is left. */
    @Test
    fun everyPasswordArrayIsWipedAfterSuccessAndFailure() = runTest {
        val f = opened()
        val secrets = f.port.backend.secrets
        assertEquals("create and two saves", 3, secrets.size)
        fun wiped(what: String, count: Int) {
            runCurrent()
            assertEquals(what, count, secrets.size)
            assertTrue(what, secrets.allWiped())
            secrets.clear()
        }
        wiped("create, save", 3)

        f.holder.open(f.model.items.first().id)
        runCurrent()
        f.holder.reveal()
        wiped("reveal", 1)
        assertEquals("the text on screen is its own", "s3cret-ada", f.entry?.revealed?.drawn())
        f.holder.withPassword { }
        wiped("copy", 1)

        f.holder.edit()
        f.holder.save("not an address", "ada", "typed", "")
        wiped("refused save", 1)
        assertNotNull(f.editor?.error)
        f.holder.dismissDialog()

        f.holder.askChangePassword()
        f.holder.changePassword("not the old one", "long enough 1", "long enough 1")
        wiped("refused change", 2)
        f.holder.changePassword(PASSWORD, "long enough 1", "long enough 1")
        wiped("change", 2)

        f.port.lock(LockReason.MANUAL)
        runCurrent()
        f.holder.unlock.submit("not it at all")
        wiped("wrong password", 1)
        advanceTimeBy(60_000)
        f.holder.unlock.submit("long enough 1")
        wiped("unlock", 1)
        assertEquals(VaultState.UNLOCKED, f.model.vault)
    }

    /** The screen goes while the vault is at work: its coroutines are cancelled. */
    @Test
    fun aPasswordArrayIsWipedWhenTheScreenGoesMeanwhile() = runTest {
        val port = PreviewVaultPort(
            clock = { testScheduler.currentTime },
            workContext = EmptyCoroutineContext,
            deriveMs = 700,
        )
        val screen = CoroutineScope(backgroundScope.coroutineContext + Job())
        val holder = VaultUiState(port, screen, clock = { testScheduler.currentTime })
        runCurrent()
        // Cancelled before its coroutine ran: no array was made at all.
        val gone = CoroutineScope(backgroundScope.coroutineContext + Job())
        VaultUiState(port, gone).create(PASSWORD, PASSWORD)
        gone.cancel()
        runCurrent()
        assertTrue(port.backend.secrets.isEmpty())

        holder.create(PASSWORD, PASSWORD)
        advanceTimeBy(5_000)
        runCurrent()
        assertEquals(VaultState.UNLOCKED, port.state.value)
        val id = port.backend.saveLogin("https://example.com", "ada", "s3cret-ada", 0)
        port.backend.secrets.clear()

        // Taken over inside the vault call, so the cancelled way back doesn't lose it.
        val reading = CoroutineScope(backgroundScope.coroutineContext + Job())
        val cancelledInside = object : VaultPort by port {
            override suspend fun <T> use(block: (VaultBackend) -> T): T =
                port.use { backend -> block(backend).also { reading.cancel() } }
        }
        var given = false
        val job = reading.launch { cancelledInside.withRevealed(id) { given = true } }
        runCurrent()
        assertTrue(job.isCancelled)
        assertFalse("a cancelled screen gets nothing", given)
        assertEquals(1, port.backend.secrets.size)
        assertTrue(port.backend.secrets.allWiped())
        screen.cancel()
    }

    // ----- typed passwords -----

    private fun SecretField.type(text: String) {
        assertTrue("starts empty", isEmpty)
        insert(text)
    }

    @Test
    fun theFormThatMakesTheVaultIsWipedOnceItIsMadeAndNotBefore() = runTest {
        val port = fixture().port
        var refuse = true
        val refusing = object : VaultPort by port {
            override suspend fun create(password: ByteArray) {
                if (refuse) throw VaultFailure.Io("test")
                port.create(password)
            }
        }
        val holder = VaultUiState(refusing, backgroundScope)
        runCurrent()
        holder.newPassword.type(PASSWORD)
        holder.repeatPassword.type(PASSWORD)
        holder.create()
        runCurrent()
        assertEquals(VaultText(R.string.vault_error_io), holder.model.value.createError)
        assertEquals("a failure leaves what was typed", PASSWORD.length, holder.newPassword.length)
        // The settings open over the form and close again: it is still there behind them.
        holder.openSettings()
        holder.dismissDialog()
        assertEquals(PASSWORD.length, holder.repeatPassword.length)

        refuse = false
        holder.create()
        runCurrent()
        assertEquals(VaultState.UNLOCKED, holder.model.value.vault)
        assertTrue(holder.newPassword.isWiped())
        assertTrue(holder.repeatPassword.isWiped())
    }

    @Test
    fun theUnlockFormKeepsAWrongPasswordAndIsWipedByTheRightOne() = runTest {
        val f = opened()
        f.holder.lockNow()
        runCurrent()
        val field = f.holder.unlock.password
        field.type("not it")
        f.holder.unlock.submit()
        runCurrent()
        assertEquals("as before: it can be corrected", "not it".length, field.length)
        f.holder.unlock.submit(PASSWORD)
        runCurrent()
        assertEquals(VaultState.UNLOCKED, f.model.vault)
        assertTrue(field.isWiped())

        // Opened another way while something stood in the form, and locked with something in it.
        f.port.biometric.enableNow()
        f.holder.lockNow()
        runCurrent()
        field.type("half a passw")
        f.holder.unlock.biometric { f.port.biometric.unlockNow() }
        runCurrent()
        assertEquals(VaultState.UNLOCKED, f.model.vault)
        assertTrue(field.isWiped())
        field.type("x")
        f.port.lock(LockReason.TIMER)
        runCurrent()
        assertTrue(field.isWiped())

        // Leaving the screen of a locked vault.
        field.type("half a passw")
        f.holder.clearSecrets()
        assertTrue(field.isWiped())
    }

    @Test
    fun aFormOfItsOwnWipesItsPasswordToo() = runTest {
        val f = opened()
        f.holder.lockNow()
        runCurrent()
        val dialog = UnlockUiState(f.port, backgroundScope)
        dialog.submit(PASSWORD)
        runCurrent()
        assertEquals(VaultState.UNLOCKED, f.port.state.value)
        assertTrue(dialog.password.isWiped())
        dialog.password.type("x")
        dialog.reset()
        assertTrue(dialog.password.isWiped())
    }

    @Test
    fun theEditorsPasswordIsWipedHoweverTheEditorCloses() = runTest {
        val f = opened()
        val field = f.holder.loginPassword
        val id = f.model.items.first().id
        fun openEditor() {
            f.holder.open(id)
            runCurrent()
            f.holder.edit()
            field.type("typed")
        }
        openEditor()
        f.holder.save("not an address", "ada", "")
        runCurrent()
        assertEquals("a refused entry stays as typed", 5, field.length)
        f.holder.save("https://example.com", "ada", "")
        runCurrent()
        assertNotNull(f.entry)
        assertTrue("saved", field.isWiped())

        openEditor()
        f.holder.backToEntry()
        runCurrent()
        assertTrue("cancelled", field.isWiped())
        openEditor()
        f.holder.dismissDialog()
        assertTrue("closed", field.isWiped())
        openEditor()
        f.holder.clearSecrets()
        assertTrue("left", field.isWiped())
        openEditor()
        f.port.lock(LockReason.BACKGROUND)
        runCurrent()
        assertTrue("locked", field.isWiped())
    }

    @Test
    fun changePasswordIsWipedHoweverItEnds() = runTest {
        val f = opened()
        val fields = listOf(f.holder.oldPassword, f.holder.newPassword, f.holder.repeatPassword)
        fun open(old: String) {
            f.holder.askChangePassword()
            fields[0].type(old)
            fields[1].type("long enough 1")
            fields[2].type("long enough 1")
        }
        open("not the old one")
        f.holder.changePassword()
        runCurrent()
        assertTrue("a refused change stays as typed", fields.none { it.isEmpty })
        f.holder.dismissDialog()
        assertTrue("cancelled", fields.all { it.isWiped() })
        open(PASSWORD)
        f.holder.clearSecrets()
        assertTrue("left", fields.all { it.isWiped() })
        open(PASSWORD)
        f.port.lock(LockReason.TIMER)
        runCurrent()
        assertTrue("locked", fields.all { it.isWiped() })
        f.holder.unlock.submit(PASSWORD)
        runCurrent()
        open(PASSWORD)
        f.holder.changePassword()
        runCurrent()
        assertNull(f.model.dialog)
        assertTrue("changed", fields.all { it.isWiped() })
    }

    /** A lock or a closed form right behind the button: the vault still gets what was typed, whole. */
    @Test
    fun whatTheButtonSentIsNotTouchedByAWipeBehindIt() = runTest {
        val f = fixture()
        f.holder.newPassword.type(PASSWORD)
        f.holder.repeatPassword.type(PASSWORD)
        f.holder.create()
        f.holder.clearSecrets()
        runCurrent()
        f.holder.lockNow()
        runCurrent()
        f.holder.unlock.submit(PASSWORD)
        runCurrent()
        assertEquals(VaultState.UNLOCKED, f.model.vault)
    }

    // ----- add, edit, delete -----

    @Test
    fun aRefusedEntryNamesItsField() = runTest {
        val f = opened()
        f.holder.add()
        f.holder.save("not an address", "u", "p", "")
        runCurrent()
        assertEquals(EntryField.SITE, f.editor?.errorField)
        assertEquals(VaultText(R.string.vault_error_invalid_site), f.editor?.error)
        assertFalse(f.editor?.busy ?: true)

        f.holder.save("https://new.example", "u", "", "")
        runCurrent()
        assertEquals(EntryField.PASSWORD, f.editor?.errorField)

        f.holder.save("new.example/login", "u", "p", "a note")
        runCurrent()
        assertNull(f.model.dialog)
        assertEquals(VaultText(R.string.vault_saved), f.model.notice)
        assertEquals(3, f.model.items.size)
        assertTrue(f.model.items.any { it.origin == "https://new.example" && it.hasNote })
    }

    @Test
    fun editingWithAnEmptyPasswordKeepsTheStoredOne() = runTest {
        val f = opened()
        val id = f.model.items.first().id
        f.holder.open(id)
        runCurrent()
        f.holder.edit()
        assertEquals("ada", f.editor?.username)
        f.holder.save("https://example.com", "ada.l", "", "changed")
        runCurrent()
        // Back on the entry, with the new values and nothing revealed.
        assertEquals("ada.l", f.entry?.detail?.username)
        assertEquals("changed", f.entry?.detail?.note)
        assertNull(f.entry?.revealed)
        f.holder.reveal()
        runCurrent()
        assertEquals("s3cret-ada", f.entry?.revealed?.drawn())
    }

    /** Typed and emptied again is "nothing typed": the vault gets null, never an empty password. */
    @Test
    fun aPasswordTypedAndClearedAgainKeepsTheStoredOneToo() = runTest {
        val f = opened()
        f.holder.open(f.model.items.first().id)
        runCurrent()
        f.holder.edit()
        assertTrue("the stored password is not fetched for editing", f.holder.loginPassword.isEmpty)
        assertEquals(0, f.port.backend.reveals)
        f.holder.loginPassword.type("new one")
        f.holder.loginPassword.selectAll()
        f.holder.loginPassword.deleteBackward()
        f.port.backend.secrets.clear()
        f.holder.save("https://example.com", "ada.l", "")
        runCurrent()
        assertEquals("ada.l", f.entry?.detail?.username)
        assertTrue("no password went to the vault", f.port.backend.secrets.isEmpty())
        var stored: String? = null
        f.holder.withPassword { stored = it }
        runCurrent()
        assertEquals("s3cret-ada", stored)
    }

    @Test
    fun cancellingTheEditorGoesBackToTheEntry() = runTest {
        val f = opened()
        f.holder.open(f.model.items.first().id)
        runCurrent()
        f.holder.edit()
        f.holder.backToEntry()
        runCurrent()
        assertNotNull(f.entry)
        f.holder.dismissDialog()
        f.holder.add()
        f.holder.backToEntry()
        assertNull(f.model.dialog)
    }

    @Test
    fun deletingNeedsTheConfirmation() = runTest {
        val f = opened()
        f.holder.open(f.model.items.first().id)
        runCurrent()
        // Not asked yet: nothing happens.
        f.holder.confirmDelete()
        runCurrent()
        assertEquals(2, f.model.items.size)

        f.holder.askDelete()
        val asked = f.model.dialog as? VaultDialog.ConfirmDelete
        assertEquals("https://example.com", asked?.detail?.origin)
        assertEquals("ada", asked?.detail?.username)
        f.holder.backToEntry()
        assertNotNull(f.entry)
        assertEquals(2, f.model.items.size)

        f.holder.askDelete()
        f.holder.confirmDelete()
        runCurrent()
        assertNull(f.model.dialog)
        assertEquals(listOf("grace"), f.model.items.map { it.username })
        assertEquals(VaultText(R.string.vault_deleted), f.model.notice)
    }

    // ----- password, settings -----

    @Test
    fun changingThePasswordChecksTheNewOneAndTheOldOne() = runTest {
        val f = opened()
        f.holder.askChangePassword()
        fun dialog() = f.model.dialog as? VaultDialog.ChangePassword

        f.holder.changePassword(PASSWORD, "short", "short")
        assertEquals(VaultText(R.string.vault_error_too_short, 8), dialog()?.error)
        f.holder.changePassword(PASSWORD, "long enough 1", "long enough 2")
        assertEquals(VaultText(R.string.vault_error_mismatch), dialog()?.error)
        f.holder.changePassword("not the old one", "long enough 1", "long enough 1")
        runCurrent()
        assertEquals(VaultText(R.string.vault_error_wrong_password), dialog()?.error)

        f.holder.changePassword(PASSWORD, "long enough 1", "long enough 1")
        runCurrent()
        assertNull(f.model.dialog)
        assertEquals(VaultText(R.string.vault_password_changed), f.model.notice)
        f.holder.lockNow()
        runCurrent()
        f.holder.unlock.submit("long enough 1")
        runCurrent()
        assertEquals(VaultState.UNLOCKED, f.model.vault)
    }

    @Test
    fun theLockChoicesAcceptOnlyTheirValues() = runTest {
        val f = opened()
        assertEquals(15, f.port.lockMinutes.value)
        assertEquals(60, f.port.backgroundGraceSeconds.value)
        for (minutes in LOCK_MINUTE_CHOICES) {
            f.holder.setLockMinutes(minutes)
            assertEquals(minutes, f.port.lockMinutes.value)
        }
        f.holder.setLockMinutes(7)
        assertEquals(60, f.port.lockMinutes.value)

        for (seconds in BACKGROUND_GRACE_CHOICES) {
            f.holder.setBackgroundGraceSeconds(seconds)
            assertEquals(seconds, f.port.backgroundGraceSeconds.value)
        }
        f.holder.setBackgroundGraceSeconds(0)
        f.holder.setBackgroundGraceSeconds(45)
        assertEquals(0, f.port.backgroundGraceSeconds.value)
    }

    @Test
    fun theGraceChoicesHaveTheirOwnLabels() {
        assertEquals(listOf(0, 30, 60, 300), BACKGROUND_GRACE_CHOICES)
        assertEquals(
            listOf(R.string.vault_grace_0, R.string.vault_grace_30, R.string.vault_grace_60, R.string.vault_grace_300),
            BACKGROUND_GRACE_CHOICES.map(::graceLabel),
        )
    }

    @Test
    fun theSettingsOpenWithoutAVaultAndOfferToSaveIsOnUntilSwitchedOff() = runTest {
        val f = fixture()
        assertEquals(VaultState.NONE, f.model.vault)
        f.holder.openSettings()
        assertEquals(VaultDialog.Settings, f.model.dialog)
        assertTrue(f.port.offerToSave.value)
        f.holder.setOfferToSave(false)
        assertFalse(f.port.offerToSave.value)
        f.holder.setBackgroundGraceSeconds(300)
        assertEquals(300, f.port.backgroundGraceSeconds.value)
    }

    @Test
    fun switchingFingerprintUnlockOnAndOff() = runTest {
        val f = opened()
        f.holder.setBiometric(true) { f.port.biometric.enableNow() }
        runCurrent()
        assertTrue(f.port.biometric.enabled.value)
        f.holder.setBiometric(false) { error("not asked for") }
        assertFalse(f.port.biometric.enabled.value)

        // The prompt was cancelled or the key store refused: said, and still off.
        f.port.biometric.available = BioAvailability.NONE_ENROLLED
        f.holder.setBiometric(true) { f.port.biometric.enableNow() }
        runCurrent()
        assertFalse(f.port.biometric.enabled.value)
        assertEquals(VaultText(R.string.vault_bio_enable_failed), f.model.notice)
    }

    // ----- key lost -----

    @Test
    fun aVaultWithALostKeyIsDeletedOnlyAfterTheTypedWord() = runTest {
        val f = opened()
        f.holder.lockNow()
        f.port.keyLost = true
        runCurrent()
        assertEquals(VaultState.KEY_LOST, f.model.vault)

        // Not asked yet: nothing happens.
        f.holder.destroy(DESTROY_WORD)
        runCurrent()
        assertEquals(VaultState.KEY_LOST, f.port.state.value)

        f.holder.askDestroy()
        for (wrong in listOf("", "delete", "DELETE it", "yes")) {
            f.holder.destroy(wrong)
            runCurrent()
            assertEquals(VaultState.KEY_LOST, f.port.state.value)
            assertEquals(VaultDialog.ConfirmDestroy(refused = true), f.model.dialog)
        }

        f.holder.destroy(" DELETE ")
        runCurrent()
        assertEquals(VaultState.NONE, f.model.vault)
        assertNull(f.model.dialog)
        assertEquals(VaultText(R.string.vault_destroyed), f.model.notice)
    }

    @Test
    fun theDeleteQuestionIsOnlyForALostKey() = runTest {
        val f = opened()
        f.holder.askDestroy()
        assertNull(f.model.dialog)
        f.holder.lockNow()
        runCurrent()
        f.holder.askDestroy()
        assertNull(f.model.dialog)
    }

    private companion object {
        const val PASSWORD = "correct horse"
    }
}
