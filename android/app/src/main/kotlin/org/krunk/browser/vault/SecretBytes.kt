package org.krunk.browser.vault

/*
 * Secrets in Kotlin are UTF-8 byte arrays (0.19.1): a ByteArray can be wiped, a String cannot.
 *
 * Who wipes an array: whoever made it, or got it as a return value, in `finally`. A function that
 * takes one (VaultBackend, VaultController, VaultPort, SyncController, the core behind them) only
 * reads it until it returns, also when it fails or its coroutine is cancelled, and keeps no
 * reference. That holds across threads: `withContext` returns only after its block has ended.
 */

/**
 * Runs [block] with the UTF-8 bytes of [text] and wipes them afterwards, whatever happened (an
 * error, a cancelled coroutine). Call it inside the coroutine that uses the bytes: one that is
 * cancelled before it starts must not leave an array behind.
 *
 * [text] itself stays until the garbage collector takes it. Each call says why it is a String:
 * "next milestone" (Krunk's own text fields, 0.19.1) or GeckoView, whose login API has no other type.
 */
inline fun <T> withSecret(text: String, block: (ByteArray) -> T): T {
    val bytes = text.encodeToByteArray()
    try {
        return block(bytes)
    } finally {
        bytes.fill(0)
    }
}
