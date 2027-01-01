package org.krunk.browser.ui.vault

// Typing into the holders' password fields and pressing the button, for tests whose subject is not the field.

internal fun typed(text: String, maxLength: Int = SecretField.VAULT_PASSWORD_MAX) =
    SecretField(maxLength).apply { insert(text) }

internal fun VaultUiState.create(password: String, repeat: String) {
    newPassword.replaceAll(password)
    repeatPassword.replaceAll(repeat)
    create()
}

internal fun VaultUiState.changePassword(old: String, new: String, repeat: String) {
    oldPassword.replaceAll(old)
    newPassword.replaceAll(new)
    repeatPassword.replaceAll(repeat)
    changePassword()
}

internal fun VaultUiState.save(url: String, username: String, password: String, note: String) {
    loginPassword.replaceAll(password)
    save(url, username, note)
}

internal fun UnlockUiState.submit(typed: String) {
    password.replaceAll(typed)
    submit()
}

/** The whole array behind the field, used or not. */
internal fun SecretField.array(): CharArray =
    SecretField::class.java.getDeclaredField("chars").apply { isAccessible = true }.get(this) as CharArray

/** Empty, and no trace in the array. */
internal fun SecretField.isWiped(): Boolean = isEmpty && array().all { it == '\u0000' }

/** What is on screen after "Show", as the characters are read for drawing. */
internal fun Secret.drawn(): String = buildString {
    val one = CharArray(2)
    var at = 0
    while (at < this@drawn.length) {
        append(one, 0, copyCharacter(at, one))
        at = characterEnd(at)
    }
}

internal fun Secret.array(): CharArray =
    Secret::class.java.getDeclaredField("chars").apply { isAccessible = true }.get(this) as CharArray

internal fun Secret.isWiped(): Boolean = length == 0 && array().all { it == '\u0000' }
