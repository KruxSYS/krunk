package org.krunk.browser.ui.tabs

import org.junit.Assert.assertEquals
import org.junit.Test

class SwitcherStartIndexTest {
    @Test
    fun noActiveCardStartsAtTop() {
        assertEquals(0, switcherStartIndex(-1, 2))
        assertEquals(0, switcherStartIndex(-1, 4))
    }

    @Test
    fun singleTabAndFirstTwoRowsStartAtTop() {
        assertEquals(0, switcherStartIndex(0, 2))
        assertEquals(0, switcherStartIndex(0, 4))
        assertEquals(0, switcherStartIndex(1, 2))
        assertEquals(0, switcherStartIndex(3, 2))
        assertEquals(0, switcherStartIndex(5, 3))
        assertEquals(0, switcherStartIndex(7, 4))
    }

    @Test
    fun startsAtTheRowBeforeTheActiveRow() {
        // Two columns: index 4 is in row 2, the row before starts at 2.
        assertEquals(2, switcherStartIndex(4, 2))
        assertEquals(2, switcherStartIndex(5, 2))
        assertEquals(26, switcherStartIndex(29, 2))
        // Three columns: index 31 is in row 10, the row before starts at 27.
        assertEquals(3, switcherStartIndex(6, 3))
        assertEquals(27, switcherStartIndex(31, 3))
        // Four columns: index 33 is in row 8, the row before starts at 28.
        assertEquals(4, switcherStartIndex(11, 4))
        assertEquals(28, switcherStartIndex(33, 4))
    }
}
