package org.krunk.browser.ui.sync

import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

/** The order of a phone joining with the vault password (0.19.1). */
class JoinWithTest {
    private val steps = mutableListOf<String>()
    private val pw = "made up".encodeToByteArray()

    private fun joinWith(account: Result<*>, vault: Result<Boolean>) = runBlocking {
        joinWith(
            pw,
            join = {
                assertSame(pw, it)
                steps += "account"
                account
            },
            openVault = {
                assertSame(pw, it)
                steps += "vault"
                vault
            },
        )
    }

    @Test
    fun aTypingMistakeMakesNoVault() {
        val refused = IllegalStateException("not the account's password")
        assertSame(refused, joinWith(Result.failure<Unit>(refused), Result.success(true)).exceptionOrNull())
        assertEquals(listOf("account"), steps)
    }

    @Test
    fun theRightPasswordMakesTheVaultAfterTheAccountTookIt() {
        assertTrue(joinWith(Result.success(Unit), Result.success(true)).getOrThrow())
        assertEquals(listOf("account", "vault"), steps)
    }

    @Test
    fun aPhoneVaultWithAnotherPasswordDoesNotStopTheJoin() {
        val locked = Result.failure<Boolean>(IllegalStateException("another password"))
        assertFalse(joinWith(Result.success(Unit), locked).getOrThrow())
    }
}
