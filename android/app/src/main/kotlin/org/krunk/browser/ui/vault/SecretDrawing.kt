package org.krunk.browser.ui.vault

import android.graphics.Canvas
import android.graphics.Paint

/**
 * Measures and draws a secret one character at a time (0.19.1). The system's text engine keeps
 * the runs of text it has laid out in a cache of its own; this way it only ever sees single
 * characters. The price: characters that join with their neighbours (an emoji made of several,
 * a separate accent) are drawn side by side.
 */
internal class SecretPainter(private val paint: Paint, private val spacing: Float = 0f) {
    private val one = CharArray(2)
    private val dot = SECRET_DOT.toCharArray()

    val dotWidth: Float = paint.measureText(dot, 0, 1) + spacing

    fun widthOf(text: SecretCharacters, at: Int): Float = withCharacter(text, at) { units ->
        if (one[0].isISOControl()) 0f else paint.measureText(one, 0, units) + spacing
    }

    fun draw(canvas: Canvas, text: SecretCharacters, at: Int, x: Float, baseline: Float) {
        withCharacter(text, at) { units ->
            if (!one[0].isISOControl()) canvas.drawText(one, 0, units, x, baseline, paint)
        }
    }

    fun drawDot(canvas: Canvas, x: Float, baseline: Float) = canvas.drawText(dot, 0, 1, x, baseline, paint)

    private inline fun <T> withCharacter(text: SecretCharacters, at: Int, use: (Int) -> T): T {
        val units = text.copyCharacter(at, one)
        try {
            return use(units)
        } finally {
            one.fill('\u0000')
        }
    }
}

/** Where index [index] of [text] is when it is drawn in one line. */
internal inline fun xOfIndex(text: SecretCharacters, index: Int, widthOf: (Int) -> Float): Float {
    var x = 0f
    var i = 0
    while (i < index && i < text.length) {
        x += widthOf(i)
        i = text.characterEnd(i)
    }
    return x
}

/** The place between two characters that is nearest to [x] (a tap puts the cursor there). */
internal inline fun indexAtX(text: SecretCharacters, x: Float, widthOf: (Int) -> Float): Int {
    var left = 0f
    var i = 0
    while (i < text.length) {
        val width = widthOf(i)
        if (x < left + width / 2) return i
        left += width
        i = text.characterEnd(i)
    }
    return i
}

/**
 * How far a line of [total] is scrolled in a field of [width], so that the cursor at [cursor] is
 * in view: as little as possible from where it is ([from]), and no gap at the end.
 */
internal fun scrollFor(from: Float, cursor: Float, total: Float, width: Float): Float {
    val seen = when {
        cursor < from -> cursor
        cursor > from + width -> cursor - width
        else -> from
    }
    return seen.coerceIn(0f, maxOf(0f, total - width))
}

/**
 * Where each line of [text] starts when it is wrapped at [width]. It wraps between any two
 * characters (a password has no words), never inside a surrogate pair, and after a line break.
 * A line has at least one character, however narrow it is.
 */
internal inline fun lineStarts(
    text: SecretCharacters,
    width: Float,
    isBreak: (Int) -> Boolean,
    widthOf: (Int) -> Float,
): List<Int> {
    val starts = mutableListOf(0)
    var used = 0f
    var i = 0
    while (i < text.length) {
        val next = text.characterEnd(i)
        if (isBreak(i)) {
            starts += next
            used = 0f
        } else {
            val w = widthOf(i)
            if (used + w > width && starts.last() != i) {
                starts += i
                used = 0f
            }
            used += w
        }
        i = next
    }
    return starts
}
