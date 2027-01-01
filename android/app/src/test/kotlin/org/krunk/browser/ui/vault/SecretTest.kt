package org.krunk.browser.ui.vault

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SecretTest {
    private fun secret(text: String) = Secret(text.toCharArray())

    @Test
    fun itIsReadOneCharacterAtATimeWithPairsTogether() {
        val s = secret("a🔑\nb")
        val one = CharArray(2)
        assertEquals(listOf(1, 3, 4, 5), listOf(0, 1, 3, 4).map(s::characterEnd))
        assertEquals(2, s.copyCharacter(1, one))
        assertEquals("🔑", String(one))
        assertTrue(s.isLineBreak(3))
        assertEquals("a🔑\nb", s.drawn())
        assertEquals("a lone half is a character of its own", 1, secret("\uD83D").characterEnd(0))
    }

    @Test
    fun itPrintsNothingAndEqualsOnlyItself() {
        val s = secret("Жщ☂")
        assertEquals("Secret", s.toString())
        assertNotEquals(s, secret("Жщ☂"))
    }

    @Test
    fun afterAWipeThereIsNothingToDrawOrToRead() {
        val s = secret("s3cret")
        assertEquals("s3cret", s.forScreenReader())
        s.wipe()
        assertTrue(s.isWiped())
        assertEquals("", s.drawn())
        assertEquals("", s.forScreenReader())
        assertEquals(listOf(0), lineStarts(s, 30f, s::isLineBreak) { 10f })
    }
}
