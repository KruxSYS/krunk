package org.krunk.browser.ui.vault

import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.ExtractedText
import android.view.inputmethod.ExtractedTextRequest
import android.view.inputmethod.InputConnection
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The calls a keyboard app makes, and the keys of a hardware keyboard, on a [SecretField]. */
class SecretInputTest {
    private val field = SecretField(maxLength = 32)
    private val host = RecordingHost()
    private val keyboard = SecretInputConnection(field, host)
    private val keys = SecretKeys(field, host) { accent, c -> if (accent == '´'.code && c == 'e'.code) 'é'.code else 0 }

    private val text get() = field.toUtf8().decodeToString()
    private val selection get() = field.state.value.run { selectionStart to selectionEnd }

    private class RecordingHost : SecretInputHost {
        val cursors = mutableListOf<Pair<Int, Int>>()
        val watched = mutableListOf<String>()
        val actions = mutableListOf<Int?>()
        var restarts = 0
        var pastes = 0
        var keyEvents = 0
        var shown = 0

        override fun cursorMoved(state: SecretField.State) {
            cursors += state.selectionStart to state.selectionEnd
        }

        override fun textChanged(token: Int, text: ExtractedText) {
            watched += "$token:${text.text}"
        }

        override fun restartInput() {
            restarts++
        }

        override fun performAction(action: Int): Boolean = actions.add(action)

        override fun performAction(): Boolean = actions.add(null)

        override fun paste() {
            pastes++
        }

        override fun sendKey(event: KeyEvent) {
            keyEvents++
        }

        override fun showKeyboard() {
            shown++
        }
    }

    @Test
    fun typesLikeAKeyboardThatCommitsEachCharacter() {
        for (c in listOf("p", "ä", "🔑")) assertTrue(keyboard.commitText(c, 1))
        assertEquals("pä🔑", text)
        assertEquals("told after every change", listOf(1 to 1, 2 to 2, 4 to 4), host.cursors)
    }

    @Test
    fun typesLikeAKeyboardThatComposes() {
        keyboard.setComposingText("pa", 1)
        keyboard.setComposingText("pas", 1)
        assertEquals("pas", text)
        keyboard.commitText("pass", 1)
        assertEquals("pass", text)
        assertEquals(-1, field.state.value.composingStart)
        keyboard.setComposingRegion(1, 4)
        keyboard.setComposingText("ICK", 1)
        keyboard.finishComposingText()
        keyboard.commitText("!", 1)
        assertEquals("pICK!", text)
        keyboard.setSelection(1, 4)
        keyboard.commitText("", 1)
        assertEquals("p!", text)
        assertEquals(1 to 1, selection)
        keyboard.commitText("🔑🔑", 1)
        keyboard.deleteSurroundingText(1, 0)
        assertEquals("half a pair takes the other half along", "p🔑!", text)
        keyboard.deleteSurroundingTextInCodePoints(1, 1)
        assertEquals("p", text)
    }

    @Test
    fun noAnswerContainsATypedCharacter() {
        val secret = "Zq7#ä🔑"
        keyboard.getExtractedText(ExtractedTextRequest(), InputConnection.GET_EXTRACTED_TEXT_MONITOR)
        keyboard.setComposingText(secret, 1)
        keyboard.commitText(secret, 1)
        keyboard.setSelection(2, 5)
        val answers = listOf(
            keyboard.getTextBeforeCursor(100, 0),
            keyboard.getTextAfterCursor(100, 0),
            keyboard.getSelectedText(InputConnection.GET_TEXT_WITH_STYLES),
            keyboard.getExtractedText(ExtractedTextRequest(), 0)!!.text,
        )
        assertEquals(listOf(2, 2, 3, 7), answers.map { it!!.length })
        assertTrue(answers.all { answer -> answer!!.all { it == '•' } })
        assertTrue(host.watched.isNotEmpty())
        assertTrue(host.watched.all { seen -> seen.removePrefix("0:").all { it == '•' } })
        assertEquals(0, keyboard.getCursorCapsMode(-1))
    }

    @Test
    fun answersHaveTheLengthThatWasAskedFor() {
        keyboard.commitText("abcdef", 1)
        keyboard.setSelection(4, 4)
        assertEquals("••", keyboard.getTextBeforeCursor(2, 0))
        assertEquals("•", keyboard.getTextAfterCursor(1, 0))
        assertEquals("", keyboard.getTextBeforeCursor(0, 0))
        assertNull(keyboard.getTextBeforeCursor(-1, 0))
        assertNull("nothing is selected", keyboard.getSelectedText(0))
        val all = keyboard.getExtractedText(null, 0)!!
        assertEquals(4 to 4, all.selectionStart to all.selectionEnd)
        assertEquals(0, all.startOffset)
    }

    @Test
    fun aBatchIsReportedOnce() {
        keyboard.beginBatchEdit()
        keyboard.beginBatchEdit()
        keyboard.commitText("a", 1)
        keyboard.commitText("b", 1)
        assertTrue("the outer batch is still open", keyboard.endBatchEdit())
        assertTrue(host.cursors.isEmpty())
        assertFalse(keyboard.endBatchEdit())
        assertEquals(listOf(2 to 2), host.cursors)
        assertFalse("no batch is open", keyboard.endBatchEdit())
    }

    @Test
    fun whatDoesNotFitMakesTheKeyboardStartOver() {
        keyboard.commitText("a".repeat(32), 1)
        assertEquals(0, host.restarts)
        keyboard.commitText("b", 1)
        assertEquals(1, host.restarts)
        keyboard.setComposingText("bc", 1)
        assertEquals(2, host.restarts)
        assertEquals("a".repeat(32), text)
        assertTrue(field.state.value.refused)
    }

    @Test
    fun aWipeMakesTheKeyboardStartOverEvenInsideABatch() {
        keyboard.beginBatchEdit()
        keyboard.setComposingText("secret", 1)
        field.wipe()
        assertEquals(1, host.restarts)
        assertEquals("", keyboard.getTextBeforeCursor(10, 0))
    }

    @Test
    fun aClosedConnectionDoesNothingAndTheNextOneIsNotCutOff() {
        keyboard.setComposingText("ab", 1)
        val next = SecretInputConnection(field, host)
        assertEquals("a new keyboard composes nothing", -1, field.state.value.composingStart)
        keyboard.closeConnection()
        host.cursors.clear()
        assertFalse(keyboard.commitText("x", 1))
        assertFalse(keyboard.beginBatchEdit())
        assertNull(keyboard.getTextBeforeCursor(5, 0))
        assertNull(keyboard.getExtractedText(null, 0))
        next.commitText("c", 1)
        assertEquals("abc", text)
        assertEquals(listOf(3 to 3), host.cursors)
        next.closeConnection()
        assertNull(field.onChange)
    }

    @Test
    fun actionsMenuAndKeysGoToTheField() {
        keyboard.commitText("abc", 1)
        keyboard.performEditorAction(EditorInfo.IME_ACTION_DONE)
        assertEquals(listOf<Int?>(EditorInfo.IME_ACTION_DONE), host.actions)
        assertTrue(keyboard.performContextMenuAction(android.R.id.paste))
        assertEquals(1, host.pastes)
        assertTrue(keyboard.performContextMenuAction(android.R.id.selectAll))
        assertEquals(0 to 3, selection)
        assertFalse("a password is not copied", keyboard.performContextMenuAction(android.R.id.copy))
        assertFalse(keyboard.performContextMenuAction(android.R.id.cut))
        assertEquals("abc", text)
        keyboard.sendKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DEL))
        assertEquals(1, host.keyEvents)
    }

    @Test
    fun theKeyboardIsAskedForAPasswordAndNotToLearnIt() {
        keyboard.commitText("abc", 1)
        keyboard.setSelection(1, 2)
        val info = EditorInfo().apply { forSecret(field.state.value, EditorInfo.IME_ACTION_NEXT) }
        // TYPE_CLASS_TEXT, TYPE_TEXT_VARIATION_PASSWORD, TYPE_TEXT_FLAG_NO_SUGGESTIONS
        assertEquals(0x1 or 0x80 or 0x80000, info.inputType)
        assertEquals(EditorInfo.IME_ACTION_NEXT, info.imeOptions and EditorInfo.IME_MASK_ACTION)
        assertTrue(info.imeOptions and EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING != 0)
        assertEquals(1 to 2, info.initialSelStart to info.initialSelEnd)
        assertNull(info.hintText)
    }

    @Test
    fun hardwareKeysTypeMoveAndDelete() {
        fun type(c: Char) = keys.press(KeyEvent.KEYCODE_UNKNOWN, c.code)
        "pass word".forEach { assertTrue(type(it)) }
        assertEquals("pass word", text)
        assertTrue(keys.press(KeyEvent.KEYCODE_MOVE_HOME, 0))
        assertTrue(keys.press(KeyEvent.KEYCODE_FORWARD_DEL, 0x7f))
        assertTrue(keys.press(KeyEvent.KEYCODE_DPAD_RIGHT, 0, shift = true))
        assertTrue(keys.press(KeyEvent.KEYCODE_DPAD_RIGHT, 0, shift = true))
        type('X')
        assertEquals("Xs word", text)
        assertTrue(keys.press(KeyEvent.KEYCODE_MOVE_END, 0))
        assertTrue(keys.press(KeyEvent.KEYCODE_DEL, 0x8))
        assertEquals("Xs wor", text)
        keys.press(KeyEvent.KEYCODE_UNKNOWN, 0x1F511)
        assertEquals("Xs wor🔑", text)
        keys.press(KeyEvent.KEYCODE_A, 0, ctrl = true)
        keys.press(KeyEvent.KEYCODE_DEL, 0)
        assertEquals("", text)
        assertTrue(keys.press(KeyEvent.KEYCODE_V, 0, ctrl = true))
        assertTrue(keys.press(KeyEvent.KEYCODE_INSERT, 0, shift = true))
        assertEquals(2, host.pastes)
    }

    @Test
    fun aDeadKeyAndTheNextLetterBecomeOne() {
        val accent = KeyCharacterMap.COMBINING_ACCENT or '´'.code
        assertTrue(keys.press(KeyEvent.KEYCODE_UNKNOWN, accent))
        assertEquals("", text)
        keys.press(KeyEvent.KEYCODE_E, 'e'.code)
        keys.press(KeyEvent.KEYCODE_UNKNOWN, accent)
        keys.press(KeyEvent.KEYCODE_Q, 'q'.code)
        assertEquals("no such pair: the letter alone", "éq", text)
    }

    @Test
    fun enterIsTheActionAndFocusKeysAreLeftAlone() {
        assertTrue(keys.press(KeyEvent.KEYCODE_ENTER, '\n'.code))
        assertTrue(keys.press(KeyEvent.KEYCODE_NUMPAD_ENTER, '\n'.code))
        assertEquals(listOf<Int?>(null, null), host.actions)
        assertTrue(keys.press(KeyEvent.KEYCODE_DPAD_CENTER, 0))
        assertEquals(1, host.shown)
        for (code in listOf(
            KeyEvent.KEYCODE_TAB,
            KeyEvent.KEYCODE_DPAD_UP,
            KeyEvent.KEYCODE_DPAD_DOWN,
            KeyEvent.KEYCODE_BACK,
            KeyEvent.KEYCODE_ESCAPE,
        )) {
            assertFalse(keys.press(code, if (code == KeyEvent.KEYCODE_TAB) '\t'.code else 0))
        }
        assertFalse("copy and cut do nothing", keys.press(KeyEvent.KEYCODE_C, 0, ctrl = true))
        assertEquals("", text)
    }
}
