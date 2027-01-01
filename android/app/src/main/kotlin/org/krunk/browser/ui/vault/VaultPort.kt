package org.krunk.browser.ui.vault

import android.app.Activity
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import org.krunk.browser.vault.BioAvailability
import org.krunk.browser.vault.BioOffReason
import org.krunk.browser.vault.LockReason
import org.krunk.browser.vault.VaultBackend
import org.krunk.browser.vault.VaultFailure
import org.krunk.browser.vault.VaultState

/**
 * What the vault screens need from the vault: the members of `VaultController` they call, and
 * nothing else. The screens and their state holders take this, so they run against a fake in
 * tests and against the in-memory [PreviewVaultPort] until the controller is wired in
 * ([vaultPort]).
 *
 * Passwords are UTF-8 arrays that stay the caller's to wipe: they are read until the call returns,
 * also when it fails or is cancelled (see `SecretBytes.kt`).
 */
interface VaultPort {
    val state: StateFlow<VaultState>

    /** One event per lock, whatever caused it. */
    val lockEvents: SharedFlow<LockReason>

    @Throws(VaultFailure::class)
    suspend fun create(password: ByteArray)

    /** Takes about a second (the password derivation). */
    @Throws(VaultFailure::class)
    suspend fun unlock(password: ByteArray)

    /** Milliseconds until the next password attempt is allowed (0 = now). */
    fun retryWaitMs(): Long

    fun lock(reason: LockReason = LockReason.MANUAL)

    @Throws(VaultFailure::class)
    suspend fun changePassword(old: ByteArray, new: ByteArray)

    /** Runs [block] off the main thread; throws [VaultFailure.Locked] when not unlocked. */
    @Throws(VaultFailure::class)
    suspend fun <T> use(block: (VaultBackend) -> T): T

    /** The "device key lost" way out: removes the vault; the state becomes NONE. */
    suspend fun destroy()

    /** "Try again" on the key-lost screen: the key store is asked anew. */
    fun recheckKey()

    val biometric: BiometricPort

    /** The lock timer (minutes without vault use). */
    val lockMinutes: StateFlow<Int>

    fun setLockMinutes(minutes: Int)

    /**
     * How long the vault stays open after Krunk left the foreground: one of
     * [BACKGROUND_GRACE_CHOICES], 0 = locks at once.
     */
    val backgroundGraceSeconds: StateFlow<Int>

    fun setBackgroundGraceSeconds(seconds: Int)

    /** Whether pages' sign-ins are offered for saving. Readable and settable without a vault. */
    val offerToSave: StateFlow<Boolean>

    fun setOfferToSave(on: Boolean)

    /** Whether a strong password is suggested for a page's new-password field. */
    val suggestPasswords: StateFlow<Boolean>

    fun setSuggestPasswords(on: Boolean)

    /** `VaultBackend.minPasswordLength()`, readable without an unlocked vault. */
    val minPasswordLength: Int
}

/**
 * Fetches the password of login [id], gives its bytes to [block] and wipes them. The array is
 * taken over inside the vault call: a coroutine cancelled on the way back would lose a returned one.
 */
internal suspend fun <T> VaultPort.withRevealed(id: String, block: (ByteArray) -> T): T {
    var bytes: ByteArray? = null
    try {
        use { bytes = it.reveal(id) }
        return block(checkNotNull(bytes))
    } finally {
        bytes?.fill(0)
    }
}

/** The members of `BiometricUnlock` the screens call. */
interface BiometricPort {
    fun availability(): BioAvailability

    val enabled: StateFlow<Boolean>

    /** Why biometric unlock was switched off behind the user's back, until it is on again. */
    val offReason: StateFlow<BioOffReason?>

    /** Throws when the user cancels or the key store refuses. */
    suspend fun enable(activity: Activity)

    suspend fun unlock(activity: Activity): BioUnlockOutcome

    fun disable()
}

/** The lock timer's choices (plan assumption C). */
val LOCK_MINUTE_CHOICES = listOf(1, 5, 15, 30, 60)

/** The choices of "Lock after leaving Krunk", in seconds; 0 = at once. */
val BACKGROUND_GRACE_CHOICES = listOf(0, 30, 60, 300)

/** How a fingerprint unlock ended, as the screens need to know it. */
enum class BioUnlockOutcome { UNLOCKED, CANCELLED, FELL_BACK, FAILED }
