package org.krunk.browser.vault

// The vault calls with a String, for tests whose subject is not the arrays.

suspend fun VaultController.create(password: String) = withSecret(password) { create(it) }

suspend fun VaultController.unlock(password: String) = withSecret(password) { unlock(it) }

suspend fun VaultController.changePassword(old: String, new: String) =
    withSecret(old) { o -> withSecret(new) { n -> changePassword(o, n) } }

fun VaultBackend.create(password: String, now: Long) = withSecret(password) { create(it, now) }

fun VaultBackend.unlock(password: String, now: Long) = withSecret(password) { unlock(it, now) }

fun VaultBackend.changePassword(old: String, new: String) =
    withSecret(old) { o -> withSecret(new) { n -> changePassword(o, n) } }

fun VaultBackend.saveLogin(url: String, username: String, password: String, now: Long): String =
    withSecret(password) { saveLogin(url, username, it, now) }

fun VaultBackend.revealText(id: String): String {
    val bytes = reveal(id)
    return bytes.decodeToString().also { bytes.fill(0) }
}

/** Every secret array in the list was wiped by its owner (and there was at least one). */
fun List<ByteArray>.allWiped(): Boolean = isNotEmpty() && all { a -> a.all { it == 0.toByte() } }
