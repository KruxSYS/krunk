package org.krunk.browser.ui.vault

import android.os.Bundle
import android.os.Handler
import android.text.InputType
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.inputmethod.CompletionInfo
import android.view.inputmethod.CorrectionInfo
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.ExtractedText
import android.view.inputmethod.ExtractedTextRequest
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputContentInfo
import java.nio.CharBuffer

/** What stands for each UTF-16 unit of a secret, on screen and in every answer to the keyboard. */
internal const val SECRET_DOT = "\u2022"

internal fun dots(count: Int): String = SECRET_DOT.repeat(count)

/** What the input of a [SecretField] needs from the field on screen. */
internal interface SecretInputHost {
    /** Tells the keyboard where cursor, selection and composing text are now. */
    fun cursorMoved(state: SecretField.State)

    /** For a keyboard that asked to watch the text: dots again. */
    fun textChanged(token: Int, text: ExtractedText)

    /** What the keyboard believes to be in the field is wrong now: it has to start over. */
    fun restartInput()

    /** The keyboard's action key; [action] is an `EditorInfo.IME_ACTION_*`. */
    fun performAction(action: Int): Boolean

    /** The action key as the field defines it (Enter on a hardware keyboard). */
    fun performAction(): Boolean

    fun paste()

    /** A key the keyboard app sends as a key: it takes the way of a hardware key. */
    fun sendKey(event: KeyEvent)

    fun showKeyboard()
}

/**
 * The keyboard's way into a [SecretField] (0.19.1). Not a BaseInputConnection: that one keeps the
 * text in an Editable of its own. What the keyboard types goes into the field's array; what it
 * asks about the text is answered with as many dots, so its cursor and delete logic still works.
 *
 * The characters pass through the framework on their way here (they arrive as a CharSequence):
 * those copies, and the keyboard app's own, are outside Krunk's reach.
 */
internal class SecretInputConnection(private val field: SecretField, private val host: SecretInputHost) :
    InputConnection {
    private var open = true
    private var batch = 0
    private var changed = false
    private var watching: Int? = null
    private var wipes = field.state.value.wipes
    private val listener: (SecretField.State) -> Unit = ::fieldChanged

    init {
        // A new keyboard starts without the one before it: nothing is being composed.
        field.finishComposing()
        field.onChange = listener
    }

    private val now get() = field.state.value

    private fun fieldChanged(state: SecretField.State) {
        if (state.wipes != wipes) {
            wipes = state.wipes
            host.restartInput()
        } else if (batch > 0) {
            changed = true
        } else {
            report()
        }
    }

    private fun report() {
        changed = false
        host.cursorMoved(now)
        watching?.let { host.textChanged(it, extracted()) }
    }

    /** False only once the connection is closed: the keyboard then knows that it is gone. */
    private inline fun whileOpen(action: () -> Unit): Boolean {
        if (open) action()
        return open
    }

    // ----- typing and deleting -----

    override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean = whileOpen {
        // Refused (too long): the keyboard already counts the text as typed.
        if (!field.commit(text ?: "", newCursorPosition)) host.restartInput()
    }

    override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean = whileOpen {
        if (!field.compose(text ?: "", newCursorPosition)) host.restartInput()
    }

    override fun setComposingRegion(start: Int, end: Int): Boolean = whileOpen { field.setComposingRegion(start, end) }

    override fun finishComposingText(): Boolean = whileOpen { field.finishComposing() }

    override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean = whileOpen {
        field.deleteSurrounding(beforeLength, afterLength)
    }

    override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int): Boolean = whileOpen {
        field.deleteSurroundingCharacters(beforeLength, afterLength)
    }

    override fun setSelection(start: Int, end: Int): Boolean = whileOpen { field.setSelection(start, end) }

    // ----- questions about the text: dots -----

    override fun getTextBeforeCursor(n: Int, flags: Int): CharSequence? =
        if (!open || n < 0) null else dots(minOf(n, now.selectionStart))

    override fun getTextAfterCursor(n: Int, flags: Int): CharSequence? =
        if (!open || n < 0) null else dots(minOf(n, now.length - now.selectionEnd))

    override fun getSelectedText(flags: Int): CharSequence? =
        if (!open || !now.hasSelection) null else dots(now.selectionEnd - now.selectionStart)

    override fun getExtractedText(request: ExtractedTextRequest?, flags: Int): ExtractedText? {
        if (!open) return null
        watching = if (flags and InputConnection.GET_EXTRACTED_TEXT_MONITOR != 0) request?.token ?: 0 else null
        return extracted()
    }

    private fun extracted() = ExtractedText().also {
        it.text = dots(now.length)
        it.startOffset = 0
        it.partialStartOffset = -1
        it.partialEndOffset = now.length
        it.selectionStart = now.selectionStart
        it.selectionEnd = now.selectionEnd
        it.flags = ExtractedText.FLAG_SINGLE_LINE
    }

    /** No capitals by themselves in a password. */
    override fun getCursorCapsMode(reqModes: Int): Int = 0

    // ----- keys and actions -----

    override fun performEditorAction(editorAction: Int): Boolean = whileOpen { host.performAction(editorAction) }

    /** Copy and cut are not offered: they would put what was typed on the clipboard. */
    override fun performContextMenuAction(id: Int): Boolean {
        if (!open) return false
        when (id) {
            android.R.id.paste, android.R.id.pasteAsPlainText -> host.paste()
            android.R.id.selectAll -> field.selectAll()
            else -> return false
        }
        return true
    }

    override fun sendKeyEvent(event: KeyEvent?): Boolean = whileOpen { event?.let(host::sendKey) }

    // ----- the connection itself -----

    override fun beginBatchEdit(): Boolean = whileOpen { batch++ }

    override fun endBatchEdit(): Boolean {
        if (!open || batch == 0) return false
        batch--
        if (batch == 0 && changed) report()
        return batch > 0
    }

    override fun closeConnection() {
        open = false
        // The next connection may have taken over already.
        if (field.onChange === listener) field.onChange = null
    }

    override fun commitCompletion(text: CompletionInfo?): Boolean = false

    override fun commitCorrection(correctionInfo: CorrectionInfo?): Boolean = false

    override fun commitContent(inputContentInfo: InputContentInfo, flags: Int, opts: Bundle?): Boolean = false

    override fun clearMetaKeyStates(states: Int): Boolean = false

    override fun reportFullscreenMode(enabled: Boolean): Boolean = false

    override fun performPrivateCommand(action: String?, data: Bundle?): Boolean = false

    override fun requestCursorUpdates(cursorUpdateMode: Int): Boolean = false

    override fun getHandler(): Handler? = null
}

/** A password keyboard that suggests and learns nothing, with [action] on its action key. */
internal fun EditorInfo.forSecret(state: SecretField.State, action: Int) {
    inputType = InputType.TYPE_CLASS_TEXT or
        InputType.TYPE_TEXT_VARIATION_PASSWORD or
        InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
    imeOptions = action or
        EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or
        EditorInfo.IME_FLAG_NO_FULLSCREEN or
        EditorInfo.IME_FLAG_NO_EXTRACT_UI
    initialSelStart = state.selectionStart
    initialSelEnd = state.selectionEnd
}

/** What a key of a hardware keyboard, or one sent by the keyboard app, does in a [SecretField]. */
internal class SecretKeys(
    private val field: SecretField,
    private val host: SecretInputHost,
    /** The letter a dead key and the next one make together, or 0. */
    private val combine: (accent: Int, character: Int) -> Int = KeyCharacterMap::getDeadChar,
) {
    private var accent = 0

    /**
     * [character] is the key's `unicodeChar`. True when the key was used here; the others (Tab, Up,
     * Down, Back) go on to whoever moves the focus.
     */
    fun press(code: Int, character: Int, ctrl: Boolean = false, shift: Boolean = false): Boolean {
        if (character and KeyCharacterMap.COMBINING_ACCENT != 0) {
            accent = character and KeyCharacterMap.COMBINING_ACCENT_MASK
            return true
        }
        if (!Character.isISOControl(character)) {
            val typed = if (accent == 0) character else combine(accent, character).takeIf { it != 0 } ?: character
            accent = 0
            field.insert(CharBuffer.wrap(Character.toChars(typed)))
            return true
        }
        when (code) {
            KeyEvent.KEYCODE_DEL -> field.deleteBackward()
            KeyEvent.KEYCODE_FORWARD_DEL -> field.deleteForward()
            KeyEvent.KEYCODE_DPAD_LEFT -> if (ctrl) field.moveTo(0, shift) else field.moveLeft(shift)
            KeyEvent.KEYCODE_DPAD_RIGHT -> if (ctrl) field.moveTo(field.length, shift) else field.moveRight(shift)
            KeyEvent.KEYCODE_MOVE_HOME -> field.moveTo(0, shift)
            KeyEvent.KEYCODE_MOVE_END -> field.moveTo(field.length, shift)
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> return host.performAction()
            KeyEvent.KEYCODE_DPAD_CENTER -> host.showKeyboard()
            KeyEvent.KEYCODE_PASTE -> host.paste()
            KeyEvent.KEYCODE_A -> if (ctrl) field.selectAll() else return false
            KeyEvent.KEYCODE_V -> if (ctrl) host.paste() else return false
            KeyEvent.KEYCODE_INSERT -> if (shift) host.paste() else return false
            else -> return false
        }
        return true
    }
}
