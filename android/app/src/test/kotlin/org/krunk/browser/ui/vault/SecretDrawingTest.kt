package org.krunk.browser.ui.vault

import org.junit.Assert.assertEquals
import org.junit.Test

/** Where characters, lines and the cursor go; a pair counts as one character, 10 wide like the others. */
class SecretDrawingTest {
    private fun secret(text: String) = SecretField(64).apply { insert(text) }

    private fun lines(text: String, width: Float): List<Int> {
        val s = secret(text)
        val one = CharArray(2)
        return lineStarts(s, width, isBreak = {
            s.copyCharacter(it, one)
            one[0] == '\n'
        }) { 10f }
    }

    @Test
    fun aLongPasswordWrapsBetweenCharactersAndNeverInsideAPair() {
        assertEquals(listOf(0, 3, 6), lines("abcdefgh", 30f))
        assertEquals("exactly full", listOf(0), lines("abc", 30f))
        // a 🔑 b | 🔑 c: the keys take two units and one place.
        assertEquals(listOf(0, 4), lines("a🔑b🔑c", 30f))
        assertEquals(listOf(0, 2, 4), lines("🔑🔑🔑", 10f))
        assertEquals(listOf(0), lines("", 30f))
    }

    @Test
    fun aLineBreakStartsALineAndANarrowViewStillShowsEverything() {
        assertEquals(listOf(0, 3, 6), lines("ab\ncdeg", 30f))
        assertEquals(listOf(0, 1, 2), lines("abc", 5f))
    }

    @Test
    fun placesInALineAndBack() {
        val s = secret("a🔑b")
        assertEquals(listOf(0f, 10f, 20f, 30f), listOf(0, 1, 3, 4).map { at -> xOfIndex(s, at) { 10f } })
        assertEquals(listOf(0, 0, 1, 3, 4, 4), listOf(-5f, 4f, 6f, 18f, 26f, 90f).map { x -> indexAtX(s, x) { 10f } })
    }

    @Test
    fun theCursorStaysInView() {
        assertEquals("fits", 0f, scrollFor(0f, 40f, 40f, 100f))
        assertEquals("typing at the end", 50f, scrollFor(0f, 150f, 150f, 100f))
        assertEquals("inside the part in view", 50f, scrollFor(50f, 80f, 150f, 100f))
        assertEquals("to the left of it", 20f, scrollFor(50f, 20f, 150f, 100f))
        assertEquals("no gap after a deletion", 10f, scrollFor(50f, 110f, 110f, 100f))
    }

    private fun assertEquals(expected: Float, actual: Float) = assertEquals(expected, actual, 0.001f)

    private fun assertEquals(message: String, expected: Float, actual: Float) =
        assertEquals(message, expected, actual, 0.001f)
}
