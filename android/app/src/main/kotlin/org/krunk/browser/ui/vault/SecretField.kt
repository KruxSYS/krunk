package org.krunk.browser.ui.vault

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.krunk.browser.vault.Utf8

/** Characters that are drawn one at a time and never become a String on the way ([SecretField], [Secret]). */
internal interface SecretCharacters {
    /** In UTF-16 units, as every index here. */
    val length: Int

    /** Where the character that starts at [at] ends: one further, two for a surrogate pair. */
    fun characterEnd(at: Int): Int

    /**
     * Copies the character that starts at [at] into [into] (two slots: a surrogate pair stays
     * together) and returns how many UTF-16 units it has. The caller wipes [into].
     */
    fun copyCharacter(at: Int, into: CharArray): Int
}

/**
 * The content of a password field (0.19.1): one fixed CharArray that is edited in place and can
 * be wiped. Nothing here makes a String, and what it publishes ([state]) is numbers only.
 *
 * - The array has its full size from the start, so it never grows and leaves no copy behind; what
 *   an edit frees at its end is zeroed.
 * - Input that does not fit is refused as a whole and [State.refused] says so: a password cut
 *   short in silence would lock its owner out.
 * - Indexes are UTF-16 units, as the keyboard counts. Cursor, selection and deletions never fall
 *   between the two halves of a surrogate pair.
 *
 * Free of Compose and Android, so the rules run in JVM tests. Main thread only. It is never saved:
 * after a rotation or a new process the field is empty.
 */
class SecretField(
    val maxLength: Int = VAULT_PASSWORD_MAX,
    /** Called when the content was edited (typed, pasted, deleted; not wiped), within that call. */
    private val onEdit: () -> Unit = {},
) : SecretCharacters {
    /** What may be known of the content. No character of it, so it may be printed and compared. */
    data class State(
        val length: Int = 0,
        /** The moving end of the selection; the other end is [anchor]. */
        val cursor: Int = 0,
        val anchor: Int = 0,
        /** What the keyboard is still composing, or -1. */
        val composingStart: Int = -1,
        val composingEnd: Int = -1,
        /** The last input did not fit and was left out. */
        val refused: Boolean = false,
        /** Counts the changes of the content, also those that leave the numbers as they were. */
        val edits: Int = 0,
        /** Counts the wipes: the keyboard has to start over then. */
        val wipes: Int = 0,
    ) {
        val selectionStart: Int get() = minOf(cursor, anchor)
        val selectionEnd: Int get() = maxOf(cursor, anchor)
        val hasSelection: Boolean get() = cursor != anchor
        val isEmpty: Boolean get() = length == 0
    }

    private val chars = CharArray(maxLength)

    /** Goes ahead of [state] during an edit: positions are checked against the new content. */
    private var size = 0
    private val _state = MutableStateFlow(State())
    val state: StateFlow<State> = _state.asStateFlow()

    /** Called after every change, in the same call (the keyboard is told at once, not a frame later). */
    internal var onChange: ((State) -> Unit)? = null

    override val length: Int get() = size
    val isEmpty: Boolean get() = size == 0

    private val now: State get() = _state.value

    private fun publish(next: State) {
        if (next == now) return
        _state.value = next
        onChange?.invoke(next)
    }

    // ----- typing -----

    /** Typed or pasted: replaces the selection (or goes in at the cursor). False when it does not fit. */
    fun insert(text: CharSequence): Boolean {
        val s = now
        return replace(s.selectionStart, s.selectionEnd, text) { it.copy(composingStart = -1, composingEnd = -1) }
    }

    /** The whole content becomes [text] (an accessibility service sets it that way). */
    fun replaceAll(text: CharSequence): Boolean =
        replace(0, length, text) { it.copy(composingStart = -1, composingEnd = -1) }

    /** The keyboard's `commitText`: [text] replaces what it is composing, else the selection. */
    fun commit(text: CharSequence, newCursorPosition: Int): Boolean {
        val (from, to) = target()
        return replace(from, to, text) {
            val at = cursorAfter(from, text.length, newCursorPosition)
            it.copy(composingStart = -1, composingEnd = -1, cursor = at, anchor = at)
        }
    }

    /** The keyboard's `setComposingText`: like [commit], and [text] stays what it is composing. */
    fun compose(text: CharSequence, newCursorPosition: Int): Boolean {
        val (from, to) = target()
        return replace(from, to, text) {
            val at = cursorAfter(from, text.length, newCursorPosition)
            val composing = text.isNotEmpty()
            it.copy(
                composingStart = if (composing) from else -1,
                composingEnd = if (composing) from + text.length else -1,
                cursor = at,
                anchor = at,
            )
        }
    }

    fun setComposingRegion(start: Int, end: Int) {
        val (from, to) = wholeCharacters(start, end)
        publish(
            if (from == to) {
                now.copy(composingStart = -1, composingEnd = -1)
            } else {
                now.copy(composingStart = from, composingEnd = to)
            },
        )
    }

    fun finishComposing() = publish(now.copy(composingStart = -1, composingEnd = -1))

    // ----- deleting -----

    /** Backspace: the selection, else the character before the cursor. */
    fun deleteBackward() {
        val s = now
        if (s.hasSelection) insert("") else delete(before(s.cursor), s.cursor)
    }

    fun deleteForward() {
        val s = now
        if (s.hasSelection) insert("") else delete(s.cursor, after(s.cursor))
    }

    private fun delete(from: Int, to: Int) {
        if (from == to) return
        replace(from, to, "") { it.copy(composingStart = -1, composingEnd = -1) }
    }

    /**
     * The keyboard's `deleteSurroundingText`: [before] and [after] UTF-16 units around the
     * selection and what is being composed, which both stay. Half a surrogate pair takes the
     * other half along.
     */
    fun deleteSurrounding(before: Int, after: Int) {
        val s = now
        val left = if (s.composingStart >= 0) minOf(s.selectionStart, s.composingStart) else s.selectionStart
        val right = if (s.composingStart >= 0) maxOf(s.selectionEnd, s.composingEnd) else s.selectionEnd
        val to = ceiling(right + after.coerceIn(0, length - right))
        val from = floor(left - before.coerceIn(0, left))
        if (to > right) replace(right, to, "") { it.copy(cursor = s.cursor, anchor = s.anchor) }
        val gone = left - from
        if (gone == 0) return
        replace(from, left, "") {
            val composing = s.composingStart >= 0
            it.copy(
                cursor = s.cursor - gone,
                anchor = s.anchor - gone,
                composingStart = if (composing) s.composingStart - gone else -1,
                composingEnd = if (composing) s.composingEnd - gone else -1,
            )
        }
    }

    /** [deleteSurrounding], counted in whole characters. */
    fun deleteSurroundingCharacters(before: Int, after: Int) {
        val s = now
        val left = if (s.composingStart >= 0) minOf(s.selectionStart, s.composingStart) else s.selectionStart
        val right = if (s.composingStart >= 0) maxOf(s.selectionEnd, s.composingEnd) else s.selectionEnd
        var from = left
        var n = 0
        while (n++ < before && from > 0) from = before(from)
        var to = right
        n = 0
        while (n++ < after && to < length) to = after(to)
        deleteSurrounding(left - from, to - right)
    }

    // ----- cursor -----

    fun setSelection(start: Int, end: Int) {
        if (start == end) return moveTo(start, extend = false)
        val (from, to) = wholeCharacters(start, end)
        publish(if (start <= end) now.copy(anchor = from, cursor = to) else now.copy(anchor = to, cursor = from))
    }

    fun selectAll() = publish(now.copy(anchor = 0, cursor = length))

    /** [extend]: with Shift held, the other end of the selection stays. */
    fun moveTo(index: Int, extend: Boolean) {
        val at = floor(index.coerceIn(0, length))
        publish(now.copy(cursor = at, anchor = if (extend) now.anchor else at))
    }

    /** One character to the left; a selection collapses to its start instead. */
    fun moveLeft(extend: Boolean) {
        val s = now
        if (s.hasSelection && !extend) moveTo(s.selectionStart, false) else moveTo(before(s.cursor), extend)
    }

    fun moveRight(extend: Boolean) {
        val s = now
        if (s.hasSelection && !extend) moveTo(s.selectionEnd, false) else moveTo(after(s.cursor), extend)
    }

    // ----- the content -----

    /** The content as UTF-8, in an array of its own that the caller wipes ([withUtf8] does both). */
    fun toUtf8(): ByteArray = Utf8.encode(chars, length)

    /** Whether both fields hold the same text (looks at all of it, whatever differs first). */
    fun contentEquals(other: SecretField): Boolean {
        if (length != other.length) return false
        var difference = 0
        for (i in 0 until length) difference = difference or (chars[i].code xor other.chars[i].code)
        return difference == 0
    }

    override fun characterEnd(at: Int): Int = after(at)

    override fun copyCharacter(at: Int, into: CharArray): Int {
        val units = after(at) - at
        for (i in 0 until units) into[i] = chars[at + i]
        return units
    }

    /** Zeroes the whole array. The field is empty then, as if nothing had been typed. */
    fun wipe() {
        chars.fill(ZERO)
        size = 0
        val s = now
        if (s == State(edits = s.edits, wipes = s.wipes)) return
        publish(State(edits = s.edits + 1, wipes = s.wipes + 1))
    }

    override fun toString(): String = "SecretField"

    // ----- inside -----

    /**
     * [text] instead of the characters [from] until [to]; the cursor goes behind it unless [then]
     * says otherwise. Nothing is changed when the result is too long.
     */
    private fun replace(from: Int, to: Int, text: CharSequence, then: (State) -> State): Boolean {
        val s = now
        val old = size
        val added = text.length
        val next = old - (to - from) + added
        if (next > maxLength) {
            publish(s.copy(refused = true))
            return false
        }
        chars.copyInto(chars, destinationOffset = from + added, startIndex = to, endIndex = old)
        for (i in 0 until added) chars[from + i] = text[i]
        if (next < old) chars.fill(ZERO, next, old)
        size = next
        val cursor = floor(from + added)
        val changed = if (added > 0 || to > from) 1 else 0
        publish(
            then(s.copy(length = next, cursor = cursor, anchor = cursor, refused = false, edits = s.edits + changed)),
        )
        if (changed > 0) onEdit()
        return true
    }

    private fun target(): Pair<Int, Int> {
        val s = now
        return if (s.composingStart >= 0) s.composingStart to s.composingEnd else s.selectionStart to s.selectionEnd
    }

    /** `InputConnection`'s newCursorPosition: from 1 on counted from the end of the text, else from its start. */
    private fun cursorAfter(from: Int, added: Int, position: Int): Int {
        val wanted = if (position > 0) from.toLong() + added + position - 1 else from.toLong() + position
        return floor(wanted.coerceIn(0, size.toLong()).toInt())
    }

    private fun wholeCharacters(a: Int, b: Int): Pair<Int, Int> =
        floor(minOf(a, b).coerceIn(0, length)) to ceiling(maxOf(a, b).coerceIn(0, length))

    private fun insidePair(i: Int) = i in 1 until length && chars[i].isLowSurrogate() && chars[i - 1].isHighSurrogate()

    private fun floor(i: Int) = if (insidePair(i)) i - 1 else i

    private fun ceiling(i: Int) = if (insidePair(i)) i + 1 else i

    private fun before(i: Int) = if (i == 0) 0 else floor(i - 1)

    private fun after(i: Int) = if (i == length) i else ceiling(i + 1)

    companion object {
        /** Far beyond any vault password: one that was typed before this limit existed must still fit. */
        const val VAULT_PASSWORD_MAX = 4096

        /** The core's limit for a login's password (`MAX_PASSWORD_CHARS`). */
        const val LOGIN_PASSWORD_MAX = 1024

        /** The core's limit for a vault password typed on the sync screens (`MAX_SECRET`). */
        const val SYNC_PASSWORD_MAX = 256

        private const val ZERO = '\u0000'
    }
}

/** Runs [block] with the field's content as UTF-8 and wipes the bytes afterwards, whatever happened. */
inline fun <T> SecretField.withUtf8(block: (ByteArray) -> T): T {
    val bytes = toUtf8()
    try {
        return block(bytes)
    } finally {
        bytes.fill(0)
    }
}

/** [withUtf8], and the field is empty from the start: for a form that lets go of what was typed at once. */
inline fun <T> SecretField.takeUtf8(block: (ByteArray) -> T): T = withUtf8 { bytes ->
    wipe()
    block(bytes)
}
