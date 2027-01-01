package org.krunk.browser.ui.vault

import android.content.ClipboardManager
import android.graphics.Paint
import android.graphics.Typeface
import android.view.InputDevice
import android.view.KeyEvent as AndroidKeyEvent
import android.view.View
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.ExtractedText
import android.view.inputmethod.InputMethodManager
import androidx.compose.foundation.focusable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.focus.FocusDirection
import androidx.compose.ui.focus.FocusEventModifierNode
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.FocusState
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.key.KeyEvent
import androidx.compose.ui.input.key.KeyInputModifierNode
import androidx.compose.ui.input.pointer.PointerIcon
import androidx.compose.ui.input.pointer.pointerHoverIcon
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.boundsInRoot
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.node.CompositionLocalConsumerModifierNode
import androidx.compose.ui.node.ModifierNodeElement
import androidx.compose.ui.node.currentValueOf
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalFontFamilyResolver
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.LocalTextToolbar
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.PlatformTextInputMethodRequest
import androidx.compose.ui.platform.PlatformTextInputModifierNode
import androidx.compose.ui.platform.TextToolbar
import androidx.compose.ui.platform.establishTextInputSession
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.editableText
import androidx.compose.ui.semantics.error
import androidx.compose.ui.semantics.insertTextAtCursor
import androidx.compose.ui.semantics.isEditable
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.onImeAction
import androidx.compose.ui.semantics.onLongClick
import androidx.compose.ui.semantics.password
import androidx.compose.ui.semantics.pasteText
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setSelection
import androidx.compose.ui.semantics.setText
import androidx.compose.ui.semantics.textSelectionRange
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontSynthesis
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.krunk.browser.R

/**
 * A password field over a [SecretField] (0.19.1): looks and acts like an OutlinedTextField with
 * dots, and the text is in the field's array only. Compose's own text fields keep every version
 * of the text as a String (undo, the keyboard's copy, the text layout, accessibility).
 *
 * Dots until the eye is tapped ([canShow]), a password keyboard that learns nothing. Whether the
 * text is shown is not kept across a recreation, and neither is the text. An accessibility service
 * gets a password field with dots, also while the eye is open.
 *
 * [help] stands below the field while there is no [error]. [onIme] is for the keyboard's Done;
 * without one Done puts the keyboard away.
 */
@Composable
internal fun PasswordField(
    field: SecretField,
    label: String,
    modifier: Modifier = Modifier,
    help: String? = null,
    error: String? = null,
    enabled: Boolean = true,
    imeAction: ImeAction = ImeAction.Next,
    canShow: Boolean = true,
    onIme: (() -> Unit)? = null,
) {
    val state by field.state.collectAsState()
    var visible by remember { mutableStateOf(false) }
    val interactions = remember { MutableInteractionSource() }
    val focused by interactions.collectIsFocusedAsState()
    val problem =
        if (state.refused) stringResource(R.string.vault_password_does_not_fit, field.maxLength) else error
    val colors = OutlinedTextFieldDefaults.colors()
    val line = rememberSecretLine(
        LocalTextStyle.current,
        when {
            !enabled -> colors.disabledTextColor
            problem != null -> colors.errorTextColor
            focused -> colors.focusedTextColor
            else -> colors.unfocusedTextColor
        },
    )
    val focus = remember { FocusRequester() }
    val eye = remember { FocusRequester() }
    val control = remember { FieldControl() }
    val toolbar = LocalTextToolbar.current
    val haptics = LocalHapticFeedback.current

    DisposableEffect(toolbar) { onDispose { control.hideMenu(toolbar) } }
    // Typing, a wipe, losing the focus: the menu belongs to what was there before.
    LaunchedEffect(state.edits) { control.hideMenu(toolbar) }
    LaunchedEffect(focused) { if (!focused) control.hideMenu(toolbar) }

    fun enter() {
        when {
            !enabled -> Unit
            focused -> control.node?.showKeyboard()
            else -> focus.requestFocus()
        }
    }

    fun openMenu() {
        enter()
        control.showMenu(toolbar, field)
    }

    val labelHalf = with(LocalDensity.current) { MaterialTheme.typography.bodySmall.lineHeight.toDp() / 2 }
    Box(
        modifier
            .fillMaxWidth()
            // As OutlinedTextField: room for the label in the border, and one node for the label and the field.
            .semantics(mergeDescendants = true) {}
            .padding(top = labelHalf)
            .defaultMinSize(OutlinedTextFieldDefaults.MinWidth, OutlinedTextFieldDefaults.MinHeight)
            .then(SecretInputElement(field, control, imeAction, onIme))
            .focusRequester(focus)
            // The eye is inside the field: a remote's arrows do not look for it there by themselves.
            .focusProperties { if (canShow) end = eye }
            .focusable(enabled, interactions)
            .then(
                if (!enabled) {
                    Modifier
                } else {
                    Modifier
                        .pointerInput(field, line) {
                            detectTapGestures(
                                onLongPress = {
                                    haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                    openMenu()
                                },
                                onTap = { at ->
                                    control.hideMenu(toolbar)
                                    enter()
                                    field.moveTo(line.indexAt(field, control.toText(at), visible), extend = false)
                                },
                            )
                        }
                        .pointerHoverIcon(PointerIcon.Text)
                },
            )
            .onPlaced { control.outer = it }
            .semantics {
                password()
                editableText = AnnotatedString(dots(state.length))
                textSelectionRange = TextRange(state.anchor, state.cursor)
                isEditable = enabled
                if (problem != null) error(problem)
                onClick {
                    enter()
                    true
                }
                onImeAction(imeAction) { control.node?.performAction() ?: false }
                if (!enabled) {
                    disabled()
                } else {
                    onLongClick {
                        openMenu()
                        true
                    }
                    setText { field.replaceAll(it) }
                    insertTextAtCursor { field.insert(it) }
                    pasteText {
                        control.node?.paste()
                        true
                    }
                    setSelection { start, end, _ ->
                        val inside = start in 0..field.length && end in 0..field.length
                        if (inside) field.setSelection(start, end)
                        inside
                    }
                }
            },
        propagateMinConstraints = true,
    ) {
        OutlinedTextFieldDefaults.DecorationBox(
            // Only whether there is something: the label goes up into the border then.
            value = if (state.isEmpty) "" else SECRET_DOT,
            innerTextField = {
                SecretLineText(
                    field = field,
                    state = state,
                    visible = visible,
                    focused = focused && enabled,
                    line = line,
                    cursorColor = if (problem != null) colors.errorCursorColor else colors.cursorColor,
                    highlight = colors.textSelectionColors.backgroundColor,
                    onPlaced = { control.inner = it },
                )
            },
            enabled = enabled,
            singleLine = true,
            visualTransformation = VisualTransformation.None,
            interactionSource = interactions,
            isError = problem != null,
            label = { Text(label) },
            trailingIcon = if (canShow) {
                {
                    Eye(visible, Modifier.focusRequester(eye).focusProperties { start = focus }) {
                        visible = !visible
                    }
                }
            } else {
                null
            },
            supportingText = (problem ?: help)?.let { { Text(it) } },
            colors = colors,
        )
    }
}

/** A [SecretField] for a form without a state holder: wiped when the form goes and at every lock of the vault. */
@Composable
internal fun rememberSecretField(port: VaultPort, maxLength: Int): SecretField {
    val field = remember(maxLength) { SecretField(maxLength) }
    DisposableEffect(field) { onDispose { field.wipe() } }
    LaunchedEffect(port, field) { port.lockEvents.collect { field.wipe() } }
    return field
}

@Composable
private fun Eye(open: Boolean, modifier: Modifier, onToggle: () -> Unit) {
    IconButton(onClick = onToggle, modifier = modifier) {
        Icon(
            if (open) Icons.Filled.VisibilityOff else Icons.Filled.Visibility,
            contentDescription = stringResource(
                if (open) R.string.vault_hide_password else R.string.vault_show_password,
            ),
        )
    }
}

// ----- the text -----

/** One line of a secret on screen: how its characters are drawn and how far it is scrolled. */
private class SecretLine(private val painter: SecretPainter, val height: Float, private val baseline: Float) {
    /** Moved while drawing so that the cursor stays in view. */
    private var scroll = 0f

    private fun x(field: SecretField, index: Int, visible: Boolean) =
        if (visible) xOfIndex(field, index) { painter.widthOf(field, it) } else index * painter.dotWidth

    fun indexAt(field: SecretField, x: Float, visible: Boolean): Int = if (visible) {
        indexAtX(field, x + scroll) { painter.widthOf(field, it) }
    } else {
        ((x + scroll) / painter.dotWidth + 0.5f).toInt().coerceIn(0, field.length)
    }

    fun DrawScope.draw(field: SecretField, visible: Boolean, cursor: Color?, highlight: Color) {
        val at = field.state.value
        val cursorWidth = 2.dp.toPx()
        val cursorX = x(field, at.cursor, visible)
        scroll = scrollFor(scroll, cursorX, x(field, field.length, visible), size.width - cursorWidth)
        if (at.hasSelection) {
            val from = x(field, at.selectionStart, visible) - scroll
            val to = x(field, at.selectionEnd, visible) - scroll
            drawRect(highlight, Offset(from, 0f), Size(to - from, size.height))
        }
        drawIntoCanvas { canvas ->
            var x = -scroll
            var i = 0
            while (i < field.length && x < size.width) {
                val width = if (visible) painter.widthOf(field, i) else painter.dotWidth
                if (x + width > 0) {
                    if (visible) {
                        painter.draw(canvas.nativeCanvas, field, i, x, baseline)
                    } else {
                        painter.drawDot(canvas.nativeCanvas, x, baseline)
                    }
                }
                x += width
                i = if (visible) field.characterEnd(i) else i + 1
            }
        }
        if (cursor != null) drawRect(cursor, Offset(cursorX - scroll, 0f), Size(cursorWidth, size.height))
    }
}

@Composable
private fun rememberSecretLine(style: TextStyle, color: Color): SecretLine {
    val density = LocalDensity.current
    val typeface by LocalFontFamilyResolver.current.resolve(
        style.fontFamily,
        style.fontWeight ?: FontWeight.Normal,
        style.fontStyle ?: FontStyle.Normal,
        style.fontSynthesis ?: FontSynthesis.All,
    )
    val measurer = rememberTextMeasurer(cacheSize = 0)
    return remember(style, color, density, typeface, measurer) {
        // A dot measured as Compose would: the same height and baseline as in every other field.
        val measured = measurer.measure(SECRET_DOT, style, maxLines = 1, density = density)
        val size = with(density) { style.fontSize.toPx() }
        val spacing = when {
            style.letterSpacing.isSp -> with(density) { style.letterSpacing.toPx() }
            style.letterSpacing.isEm -> style.letterSpacing.value * size
            else -> 0f
        }
        val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            this.color = color.toArgb()
            textSize = size
            this.typeface = typeface as? Typeface
        }
        SecretLine(SecretPainter(paint, spacing), measured.size.height.toFloat(), measured.firstBaseline)
    }
}

@Composable
private fun SecretLineText(
    field: SecretField,
    state: SecretField.State,
    visible: Boolean,
    focused: Boolean,
    line: SecretLine,
    cursorColor: Color,
    highlight: Color,
    onPlaced: (LayoutCoordinates) -> Unit,
) {
    val cursorWanted = focused && LocalWindowInfo.current.isWindowFocused && !state.hasSelection
    var cursorOn by remember { mutableStateOf(true) }
    LaunchedEffect(cursorWanted, state.edits, state.cursor) {
        cursorOn = true
        while (cursorWanted) {
            delay(CURSOR_BLINK_MS)
            cursorOn = !cursorOn
        }
    }
    Spacer(
        Modifier
            .fillMaxWidth()
            .height(with(LocalDensity.current) { line.height.toDp() })
            .clipToBounds()
            .onPlaced(onPlaced)
            // [state] only makes it draw again; what is drawn is read from the field at that moment.
            .drawBehind {
                with(line) { draw(field, visible, cursorColor.takeIf { cursorWanted && cursorOn }, highlight) }
            },
    )
}

// ----- the input -----

/** What the gestures and the accessibility actions need of the field's modifiers and layout. */
private class FieldControl {
    var node: SecretInputNode? = null
    var outer: LayoutCoordinates? = null
    var inner: LayoutCoordinates? = null
    private var menuOpen = false

    /** A place in the whole field, border and label included, as a place in the line of text. */
    fun toText(at: Offset): Float {
        val from = outer?.takeIf { it.isAttached } ?: return 0f
        val to = inner?.takeIf { it.isAttached } ?: return 0f
        return to.localPositionOf(from, at).x
    }

    /** Paste and "Select all". No copy or cut: what is typed here does not go to the clipboard. */
    fun showMenu(toolbar: TextToolbar, field: SecretField) {
        val place = inner?.takeIf { it.isAttached } ?: return
        menuOpen = true
        toolbar.showMenu(
            rect = place.boundsInRoot(),
            onPasteRequested = {
                node?.paste()
                hideMenu(toolbar)
            },
            onSelectAllRequested = if (field.isEmpty) {
                null
            } else {
                {
                    field.selectAll()
                    hideMenu(toolbar)
                }
            },
        )
    }

    fun hideMenu(toolbar: TextToolbar) {
        if (!menuOpen) return
        menuOpen = false
        toolbar.hide()
    }
}

private data class SecretInputElement(
    val field: SecretField,
    val control: FieldControl,
    val imeAction: ImeAction,
    val onDone: (() -> Unit)?,
) : ModifierNodeElement<SecretInputNode>() {
    override fun create() = SecretInputNode(field, control, imeAction, onDone)

    override fun update(node: SecretInputNode) = node.update(field, control, imeAction, onDone)
}

/**
 * The focused field's line to the keyboard: a text input session with a [SecretInputConnection],
 * and the keys of a keyboard or a remote ([SecretKeys]).
 */
private class SecretInputNode(
    private var field: SecretField,
    private var control: FieldControl,
    private var imeAction: ImeAction,
    private var onDone: (() -> Unit)?,
) : Modifier.Node(),
    PlatformTextInputModifierNode,
    FocusEventModifierNode,
    KeyInputModifierNode,
    CompositionLocalConsumerModifierNode,
    SecretInputHost {
    private var keys = SecretKeys(field, this)
    private var focused = false
    private var session: Job? = null

    private val view: View get() = currentValueOf(LocalView)
    private val keyboard: InputMethodManager get() = view.context.getSystemService(InputMethodManager::class.java)
    private val actionCode: Int
        get() = if (imeAction == ImeAction.Next) EditorInfo.IME_ACTION_NEXT else EditorInfo.IME_ACTION_DONE

    override fun onAttach() {
        control.node = this
    }

    override fun onDetach() {
        stop()
        focused = false
        if (control.node === this) control.node = null
    }

    fun update(field: SecretField, control: FieldControl, imeAction: ImeAction, onDone: (() -> Unit)?) {
        this.onDone = onDone
        if (control !== this.control) {
            this.control = control
            control.node = this
        }
        if (field === this.field && imeAction == this.imeAction) return
        stop()
        this.field = field
        this.imeAction = imeAction
        keys = SecretKeys(field, this)
        if (focused) start()
    }

    override fun onFocusEvent(focusState: FocusState) {
        if (focusState.isFocused == focused) return
        focused = focusState.isFocused
        if (focused) start() else stop()
    }

    /** Shows the keyboard too; the session lasts until the focus goes or the field does. */
    private fun start() {
        session?.cancel()
        session = coroutineScope.launch(start = CoroutineStart.UNDISPATCHED) {
            establishTextInputSession {
                startInputMethod(
                    PlatformTextInputMethodRequest { info ->
                        info.forSecret(field.state.value, actionCode)
                        SecretInputConnection(field, this@SecretInputNode)
                    },
                )
            }
        }
    }

    private fun stop() {
        session?.cancel()
        session = null
        field.finishComposing()
    }

    // ----- what the connection asks for -----

    override fun cursorMoved(state: SecretField.State) {
        if (!isAttached) return
        keyboard.updateSelection(
            view,
            state.selectionStart,
            state.selectionEnd,
            state.composingStart,
            state.composingEnd,
        )
    }

    override fun textChanged(token: Int, text: ExtractedText) {
        if (isAttached) keyboard.updateExtractedText(view, token, text)
    }

    override fun restartInput() {
        if (isAttached) keyboard.restartInput(view)
    }

    override fun sendKey(event: AndroidKeyEvent) {
        if (isAttached) keyboard.dispatchKeyEventFromInputMethod(view, event)
    }

    override fun performAction(): Boolean = performAction(actionCode)

    override fun performAction(action: Int): Boolean {
        if (!isAttached) return false
        when (action) {
            EditorInfo.IME_ACTION_NEXT -> currentValueOf(LocalFocusManager).moveFocus(FocusDirection.Next)
            EditorInfo.IME_ACTION_PREVIOUS -> currentValueOf(LocalFocusManager).moveFocus(FocusDirection.Previous)
            EditorInfo.IME_ACTION_DONE -> onDone?.invoke() ?: currentValueOf(LocalSoftwareKeyboardController)?.hide()
            else -> return performAction()
        }
        return true
    }

    /** The text comes from the clipboard as the system hands it over; only Krunk's copy is an array. */
    override fun paste() {
        if (!isAttached) return
        val clip = view.context.getSystemService(ClipboardManager::class.java).primaryClip ?: return
        if (clip.itemCount > 0) clip.getItemAt(0).text?.let(field::insert)
    }

    override fun showKeyboard() {
        if (!isAttached) return
        // The system may have ended the session while the field kept the focus.
        if (session?.isActive == true) currentValueOf(LocalSoftwareKeyboardController)?.show() else start()
    }

    // ----- keys -----

    /**
     * A remote's D-pad moves the focus also from inside a text field, and its middle button opens
     * the keyboard (as in Compose's own text fields). Only for the field itself: the eye beside
     * it gets its keys.
     */
    override fun onPreKeyEvent(event: KeyEvent): Boolean {
        val key = event.nativeKeyEvent
        val device = key.device ?: return false
        val fromDpad = device.supportsSource(InputDevice.SOURCE_DPAD) &&
            (!device.isVirtual || key.source == InputDevice.SOURCE_HDMI) &&
            key.source != InputDevice.SOURCE_KEYBOARD
        if (!focused || !fromDpad || key.action != AndroidKeyEvent.ACTION_DOWN) return false
        val direction = when (key.keyCode) {
            AndroidKeyEvent.KEYCODE_DPAD_UP -> FocusDirection.Up

            AndroidKeyEvent.KEYCODE_DPAD_DOWN -> FocusDirection.Down

            AndroidKeyEvent.KEYCODE_DPAD_LEFT -> FocusDirection.Left

            AndroidKeyEvent.KEYCODE_DPAD_RIGHT -> FocusDirection.Right

            AndroidKeyEvent.KEYCODE_DPAD_CENTER -> {
                showKeyboard()
                return true
            }

            else -> return false
        }
        return currentValueOf(LocalFocusManager).moveFocus(direction)
    }

    override fun onKeyEvent(event: KeyEvent): Boolean {
        val key = event.nativeKeyEvent
        if (!focused || key.action != AndroidKeyEvent.ACTION_DOWN) return false
        return keys.press(key.keyCode, key.unicodeChar, key.isCtrlPressed, key.isShiftPressed)
    }
}

private const val CURSOR_BLINK_MS = 500L
