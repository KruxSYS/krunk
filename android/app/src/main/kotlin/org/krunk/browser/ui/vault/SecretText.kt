package org.krunk.browser.ui.vault

import android.accessibilityservice.AccessibilityServiceInfo
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import android.view.View
import android.view.accessibility.AccessibilityManager
import android.view.accessibility.AccessibilityNodeInfo
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.LocalTextStyle
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.viewinterop.AndroidView
import kotlin.math.ceil
import org.krunk.browser.R

/**
 * A password that is shown ("Show" on a login). Takes [chars] over: [wipe] zeroes them, and from
 * then on there is nothing to draw. Not a data class: no `toString` with the password, equal only
 * to itself. Main thread only.
 */
class Secret(private val chars: CharArray) : SecretCharacters {
    private var wiped = false

    override val length: Int get() = if (wiped) 0 else chars.size

    override fun characterEnd(at: Int): Int {
        val pair = at + 1 < length && chars[at].isHighSurrogate() && chars[at + 1].isLowSurrogate()
        return if (pair) at + 2 else at + 1
    }

    override fun copyCharacter(at: Int, into: CharArray): Int {
        val units = characterEnd(at) - at
        for (i in 0 until units) into[i] = chars[at + i]
        return units
    }

    fun isLineBreak(at: Int): Boolean = chars[at] == '\n'

    fun wipe() {
        chars.fill('\u0000')
        wiped = true
    }

    /**
     * The only way to a String, for a screen reader that asks: made anew each time, kept nowhere
     * in Krunk. What the system and the screen reader do with theirs is outside its reach.
     */
    internal fun forScreenReader(): String = String(chars, 0, length)

    override fun toString(): String = "Secret"
}

/** [secret] in the fixed-width font, wrapped to the width there is, drawn one character at a time. */
@Composable
internal fun SecretText(secret: Secret, modifier: Modifier = Modifier) {
    val style = LocalTextStyle.current
    val color = LocalContentColor.current.toArgb()
    val shown = stringResource(R.string.vault_password_shown)
    val density = LocalDensity.current
    val size = with(density) { style.fontSize.toPx() }
    val lineHeight = with(density) { if (style.lineHeight.isSp) style.lineHeight.toPx() else size * LINE_HEIGHT }
    // A View, not Compose's semantics: those would hold the text for as long as it is shown.
    AndroidView(
        factory = ::SecretTextView,
        update = { it.show(secret, size, lineHeight, color, shown) },
        onRelease = SecretTextView::clear,
        modifier = modifier.fillMaxWidth(),
    )
}

private class SecretTextView(context: Context) : View(context) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { typeface = Typeface.MONOSPACE }
    private val painter = SecretPainter(paint)
    private var secret: Secret? = null
    private var lineHeight = 0f
    private var lines = listOf(0)
    private var description = ""

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
    }

    fun show(secret: Secret, size: Float, lineHeight: Float, color: Int, description: String) {
        this.secret = secret
        this.lineHeight = lineHeight
        this.description = description
        paint.textSize = size
        paint.color = color
        requestLayout()
        invalidate()
    }

    fun clear() {
        secret = null
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val limited = MeasureSpec.getMode(widthMeasureSpec) != MeasureSpec.UNSPECIFIED
        val width = if (limited) MeasureSpec.getSize(widthMeasureSpec) else Int.MAX_VALUE
        val s = secret
        lines = if (s == null) {
            listOf(0)
        } else {
            lineStarts(s, width.toFloat(), isBreak = s::isLineBreak) { painter.widthOf(s, it) }
        }
        val height = ceil(lines.size * lineHeight).toInt()
        setMeasuredDimension(if (limited) width else suggestedMinimumWidth, resolveSize(height, heightMeasureSpec))
    }

    override fun onDraw(canvas: Canvas) {
        val s = secret ?: return
        val metrics = paint.fontMetrics
        var baseline = (lineHeight - metrics.ascent - metrics.descent) / 2
        for ((n, start) in lines.withIndex()) {
            val end = minOf(lines.getOrElse(n + 1) { s.length }, s.length)
            var x = 0f
            var i = start
            while (i < end) {
                painter.draw(canvas, s, i, x, baseline)
                x += painter.widthOf(s, i)
                i = s.characterEnd(i)
            }
            baseline += lineHeight
        }
    }

    /**
     * Asked by an accessibility service, for this view, at this moment. Only one that speaks or
     * writes braille gets the password, as the user who cannot see it needs; any other learns
     * that a password is shown.
     */
    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = "android.widget.TextView"
        val s = secret ?: return
        if (readAloud()) info.text = s.forScreenReader() else info.contentDescription = description
    }

    private fun readAloud(): Boolean = context.getSystemService(AccessibilityManager::class.java)
        .getEnabledAccessibilityServiceList(
            AccessibilityServiceInfo.FEEDBACK_SPOKEN or AccessibilityServiceInfo.FEEDBACK_BRAILLE,
        )
        .isNotEmpty()
}

/** For a text style that names no line height. */
private const val LINE_HEIGHT = 1.4f
