package org.krunk.browser.ui.vault

import kotlin.random.Random
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.krunk.browser.vault.Utf8

class SecretFieldTest {
    private val field = SecretField(maxLength = 32)

    private val text get() = field.toUtf8().decodeToString()
    private val at get() = field.state.value.run { selectionStart to selectionEnd }
    private val composing get() = field.state.value.run { composingStart to composingEnd }

    /** Behind the content the array is zero, always. */
    private fun tailIsZero() = field.array().drop(field.length).all { it == '\u0000' }

    private fun typed(content: String, max: Int = 32) = SecretField(max).apply { insert(content) }

    @Test
    fun typingDeletingAndReplacingASelection() {
        field.insert("pass")
        field.insert("word")
        assertEquals("password", text)
        assertEquals(8 to 8, at)
        field.deleteBackward()
        assertEquals("passwor", text)
        assertTrue(tailIsZero())
        field.setSelection(1, 4)
        field.insert("X")
        assertEquals("pXwor", text)
        assertEquals(2 to 2, at)
        assertTrue("the freed end is zero", tailIsZero())
        field.moveTo(0, extend = false)
        field.deleteForward()
        assertEquals("Xwor", text)
        field.selectAll()
        field.deleteBackward()
        assertEquals("", text)
        assertTrue(field.array().all { it == '\u0000' })
        field.deleteBackward()
        field.deleteForward()
        assertEquals(0, field.length)
    }

    @Test
    fun aSelectionMadeBackwardsIsReplacedTheSame() {
        field.insert("abcdef")
        field.setSelection(5, 2)
        assertEquals(2 to 5, at)
        assertEquals("the moving end", 2, field.state.value.cursor)
        field.insert("🔑")
        assertEquals("ab🔑f", text)
    }

    @Test
    fun aSurrogatePairIsNeverSplit() {
        field.insert("a🔑b🔑")
        field.deleteBackward()
        assertEquals("a🔑b", text)
        // Positions inside the pair go to its edge.
        field.moveTo(2, extend = false)
        assertEquals(1 to 1, at)
        field.setSelection(2, 2)
        assertEquals(1 to 1, at)
        field.setSelection(2, 4)
        assertEquals("the whole pair is selected", 1 to 4, at)
        field.moveTo(1, extend = false)
        field.moveRight(extend = false)
        assertEquals(3 to 3, at)
        field.moveLeft(extend = false)
        assertEquals(1 to 1, at)
        field.deleteForward()
        assertEquals("ab", text)
        // Half a pair asked for by the keyboard: all of it goes.
        field.insert("🔑")
        field.deleteSurrounding(1, 0)
        assertEquals("ab", text)
        field.moveTo(1, extend = false)
        field.insert("🔑")
        field.moveTo(1, extend = false)
        field.deleteSurrounding(0, 1)
        assertEquals("ab", text)
        assertTrue(tailIsZero())
    }

    @Test
    fun anEmojiTypedInTwoHalvesBecomesOne() {
        field.insert("\uD83D")
        field.insert("\uDD11")
        assertEquals("🔑", text)
        assertEquals(2 to 2, at)
        field.deleteBackward()
        assertEquals(0, field.length)
    }

    @Test
    fun whatDoesNotFitIsLeftOutAsAWholeAndSaidSo() {
        val small = typed("123456", max = 8)
        assertFalse(small.state.value.refused)
        assertFalse(small.insert("789"))
        assertEquals("not cut short", "123456", small.toUtf8().decodeToString())
        assertTrue(small.state.value.refused)
        assertTrue(small.insert("78"))
        assertFalse("gone with the next edit that fits", small.state.value.refused)
        assertFalse(small.commit("9", 1))
        assertFalse(small.compose("9", 1))
        assertTrue(small.state.value.refused)
        small.deleteBackward()
        assertFalse(small.state.value.refused)
        // A replacement counts what it takes away.
        small.selectAll()
        assertTrue(small.insert("12345678"))
        assertFalse(small.replaceAll("123456789"))
        assertEquals("12345678", small.toUtf8().decodeToString())
    }

    @Test
    fun theKeyboardsComposingTextIsReplacedUntilItIsDone() {
        field.insert("ab")
        field.compose("x", 1)
        field.compose("xy", 1)
        assertEquals("abxy", text)
        assertEquals(2 to 4, composing)
        field.commit("XYZ", 1)
        assertEquals("abXYZ", text)
        assertEquals(-1 to -1, composing)
        field.setComposingRegion(4, 1)
        assertEquals(1 to 4, composing)
        field.finishComposing()
        assertEquals("finishing leaves the text", "abXYZ", text)
        assertEquals(-1 to -1, composing)
        field.setComposingRegion(0, 99)
        field.compose("", 1)
        assertEquals("", text)
        assertEquals(-1 to -1, composing)
    }

    @Test
    fun whereTheKeyboardPutsTheCursor() {
        field.insert("abcd")
        field.setSelection(2, 2)
        field.commit("xy", 1)
        assertEquals("behind the text", 4 to 4, at)
        field.commit("z", 2)
        assertEquals("one further", 6 to 6, at)
        field.commit("q", 0)
        assertEquals("before the text", 6 to 6, at)
        field.commit("r", -3)
        assertEquals(3 to 3, at)
        field.commit("s", Int.MAX_VALUE)
        assertEquals(field.length to field.length, at)
        field.commit("t", Int.MIN_VALUE)
        assertEquals(0 to 0, at)
    }

    @Test
    fun deletingAroundKeepsTheSelectionAndWhatIsComposed() {
        field.insert("0123456789")
        field.setSelection(4, 6)
        field.deleteSurrounding(2, 1)
        assertEquals("0145789", text)
        assertEquals(2 to 4, at)
        assertTrue(tailIsZero())
        field.deleteSurrounding(Int.MAX_VALUE, Int.MAX_VALUE)
        assertEquals("45", text)
        assertEquals(0 to 2, at)
        field.deleteSurrounding(-1, -5)
        assertEquals("45", text)

        field.replaceAll("ab")
        field.compose("cd", 1)
        field.deleteSurrounding(1, 0)
        assertEquals("acd", text)
        assertEquals(1 to 3, composing)
        assertEquals(3 to 3, at)
    }

    @Test
    fun deletingAroundInWholeCharacters() {
        field.insert("a🔑🔑|🔑🔑b")
        field.setSelection(5, 6)
        field.deleteSurroundingCharacters(1, 1)
        assertEquals("a🔑|🔑b", text)
        field.deleteSurroundingCharacters(9, 9)
        assertEquals("|", text)
        assertTrue(tailIsZero())
    }

    @Test
    fun editsAreToldAtOnceAndOnlyEdits() {
        var told = 0
        val f = SecretField(8) { told++ }
        f.insert("ab")
        f.deleteBackward()
        assertEquals(2, told)
        f.deleteForward()
        f.selectAll()
        f.insert("too long for it")
        f.wipe()
        assertEquals(2, told)
    }

    @Test
    fun theCursorStopsAtTheEnds() {
        field.insert("ab")
        field.moveRight(extend = false)
        assertEquals(2 to 2, at)
        field.moveLeft(extend = true)
        field.moveLeft(extend = true)
        field.moveLeft(extend = true)
        assertEquals(0 to 2, at)
        field.moveRight(extend = false)
        assertEquals("collapses the selection first", 2 to 2, at)
    }

    @Test
    fun aWipeLeavesNothingAndStartsOver() {
        field.insert("s3cret🔑")
        field.compose("more", 1)
        field.wipe()
        assertTrue(field.array().all { it == '\u0000' })
        val s = field.state.value
        assertEquals(SecretField.State(edits = s.edits, wipes = 1), s)
        assertEquals("", text)
        field.wipe()
        assertEquals("an empty field has nothing to wipe", 1, field.state.value.wipes)
        field.insert("again")
        assertEquals("again", text)
    }

    @Test
    fun bothFieldsOfANewPasswordAreComparedWithoutAString() {
        assertTrue(typed("pä🔑").contentEquals(typed("pä🔑", max = 64)))
        assertFalse(typed("pä🔑").contentEquals(typed("pä🔒")))
        assertFalse(typed("abc").contentEquals(typed("abcd")))
        assertTrue(typed("").contentEquals(typed("")))
    }

    @Test
    fun nothingThatCanBePrintedHoldsACharacter() {
        val secret = "Жщ☂漢"
        val f = typed(secret)
        f.compose("☃", 1)
        assertFalse(f.insert(secret.repeat(20)))
        for (printed in listOf(f.toString(), f.state.value.toString(), f.state.toString())) {
            assertFalse(printed, printed.any { it in secret || it == '☃' })
        }
        assertEquals("SecretField", f.toString())
    }

    @Test
    fun theBytesAreTheOnesTheOldPathMade() {
        for (s in listOf(
            "",
            "pä🔑",
            "plain",
            "пароль 密码",
            "\u0000\u007F\u0080\u07FF\u0800\uFFFF",
            "👩‍👩‍👧 e\u0301",
            "\uD83D",
            "a\uDD11b\uD83D",
        )) {
            val f = typed(s)
            assertArrayEquals(s, s.encodeToByteArray(), f.toUtf8())
            f.withUtf8 { assertArrayEquals(s.encodeToByteArray(), it) }
        }
        val all = StringBuilder()
        for (c in 0..0x10FFFF step 37) if (c !in 0xD800..0xDFFF) all.appendCodePoint(c)
        val chars = all.toString().toCharArray()
        val bytes = Utf8.encode(chars)
        assertArrayEquals(all.toString().encodeToByteArray(), bytes)
        assertArrayEquals(chars, Utf8.decode(bytes))
    }

    @Test
    fun theBytesAreWipedByWithUtf8AndTakenOnlyOnce() {
        val f = typed("s3cret")
        var seen = ByteArray(0)
        assertThrows(IllegalStateException::class.java) {
            f.withUtf8 {
                seen = it
                error("boom")
            }
        }
        assertEquals(6, seen.size)
        assertTrue(seen.all { it == 0.toByte() })
        assertEquals("kept for another try", 6, f.length)
        f.takeUtf8 {
            seen = it
            assertEquals("s3cret", it.decodeToString())
            assertTrue("the form lets go at once", f.array().all { c -> c == '\u0000' })
        }
        assertTrue(seen.all { it == 0.toByte() })
    }

    @Test
    fun bytesThatAreNotUtf8AreRefusedWithoutQuotingThem() {
        for (bad in listOf(byteArrayOf(0x73, -1), byteArrayOf(-61), byteArrayOf(-61, 0x73), byteArrayOf(-128))) {
            val e = assertThrows(IllegalArgumentException::class.java) { Utf8.decode(bad) }
            assertEquals("not UTF-8", e.message)
        }
    }

    /** Random edits against a String that gets the same ones: same text, zero tail, no split pair. */
    @Test
    fun aThousandRandomEditsMatchAString() {
        val random = Random(20270101)
        val bits = listOf("a", "ß", "🔑", "xyz", "👍🏽", "0", "")
        val f = SecretField(maxLength = 24)
        var model = ""
        var from = 0
        var to = 0
        fun whole(s: String, i: Int, up: Boolean) = if (i in 1 until s.length && s[i].isLowSurrogate() &&
            s[i - 1].isHighSurrogate()
        ) {
            i + (if (up) 1 else -1)
        } else {
            i
        }
        repeat(5_000) {
            when (random.nextInt(4)) {
                0, 1 -> {
                    val t = bits[random.nextInt(bits.size)]
                    val next = model.replaceRange(from, to, t)
                    assertEquals(next.length <= 24, f.insert(t))
                    if (next.length <= 24) {
                        model = next
                        from += t.length
                        to = from
                    }
                }

                2 -> {
                    val a = random.nextInt(model.length + 1)
                    val b = random.nextInt(model.length + 1)
                    f.setSelection(a, b)
                    from = whole(model, minOf(a, b), up = false)
                    to = if (a == b) from else whole(model, maxOf(a, b), up = true)
                }

                else -> {
                    if (from == to) from = if (from == 0) 0 else whole(model, from - 1, up = false)
                    model = model.removeRange(from, to)
                    to = from
                    f.deleteBackward()
                }
            }
            assertEquals(model, f.toUtf8().decodeToString())
            assertEquals(from to to, f.state.value.run { selectionStart to selectionEnd })
            assertTrue(f.array().drop(f.length).all { it == '\u0000' })
        }
    }
}
