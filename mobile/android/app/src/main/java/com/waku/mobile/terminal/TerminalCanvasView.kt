package com.waku.mobile.terminal

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Point
import android.graphics.Typeface
import android.text.InputType
import android.util.TypedValue
import android.view.ActionMode
import android.view.GestureDetector
import android.view.HapticFeedbackConstants
import android.view.KeyEvent
import android.view.Menu
import android.view.MenuItem
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.res.ResourcesCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.termux.terminal.KeyHandler
import com.termux.terminal.TerminalEmulator
import com.termux.view.TerminalRenderer
import com.waku.mobile.R
import com.waku.mobile.data.AppPreferences
import com.waku.mobile.data.TerminalDisplayMode
import com.waku.mobile.data.TerminalInputMode
import java.nio.charset.StandardCharsets
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.roundToInt

/**
 * Hidden focusable input sink used in **Direct PTY Keyboard Mode** so soft keyboard IME
 * commits, backspaces, and hardware key events are converted straight into PTY byte sequences
 * (respecting latched Ctrl/Alt modifiers and Termux [KeyHandler] escape codes) without
 * requiring a local `TerminalSession` subprocess.
 */
internal class DirectPtyInputSinkView(
    context: Context,
) : View(context) {

    var onRawBytes: (ByteArray) -> Unit = {}
    var readCtrl: () -> Boolean = { false }
    var readAlt: () -> Boolean = { false }
    var consumeLatchedModifiers: () -> Unit = {}
    var isCursorKeysAppMode: () -> Boolean = { false }
    var isKeypadAppMode: () -> Boolean = { false }
    var inputEnabled: Boolean = false

    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    override fun onCheckIsTextEditor(): Boolean = inputEnabled

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or
            InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_ACTION_NONE

        return object : BaseInputConnection(this, false) {
            override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                if (!inputEnabled || text.isNullOrEmpty()) return true
                dispatchCommittedText(text.toString())
                return true
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                if (!inputEnabled) return true
                val count = beforeLength.coerceIn(1, 4096)
                val del = ByteArray(count) { 0x7F.toByte() }
                onRawBytes(del)
                return true
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                if (!inputEnabled) return true
                if (event.action == KeyEvent.ACTION_DOWN) {
                    if (handleDirectKeyDown(event.keyCode, event)) {
                        return true
                    }
                }
                return super.sendKeyEvent(event)
            }
        }
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (!inputEnabled) return false
        return if (handleDirectKeyDown(keyCode, event)) {
            true
        } else {
            super.onKeyDown(keyCode, event)
        }
    }

    fun handleDirectKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (!inputEnabled) return false

        val ctrlDown = event.isCtrlPressed || readCtrl()
        val altDown = event.isAltPressed || readAlt()
        val shiftDown = event.isShiftPressed

        var keyMod = 0
        if (ctrlDown) keyMod = keyMod or KeyHandler.KEYMOD_CTRL
        if (altDown) keyMod = keyMod or KeyHandler.KEYMOD_ALT
        if (shiftDown) keyMod = keyMod or KeyHandler.KEYMOD_SHIFT
        if (event.isNumLockOn) keyMod = keyMod or KeyHandler.KEYMOD_NUM_LOCK

        val special = KeyHandler.getCode(
            keyCode,
            keyMod,
            isCursorKeysAppMode(),
            isKeypadAppMode(),
        )
        if (special != null) {
            consumeLatchedModifiers()
            onRawBytes(special.toByteArray(StandardCharsets.UTF_8))
            return true
        }

        val unicode = event.getUnicodeChar(event.metaState and KeyEvent.META_CTRL_MASK.inv())
        if (unicode != 0 && Character.isValidCodePoint(unicode)) {
            val encoded = encodeCodePoint(unicode, ctrlDown, altDown)
            if (encoded.isNotEmpty()) {
                consumeLatchedModifiers()
                onRawBytes(encoded)
                return true
            }
        }
        return false
    }

    private fun dispatchCommittedText(text: String) {
        val ctrlDown = readCtrl()
        val altDown = readAlt()
        if (!ctrlDown && !altDown) {
            val normalized = text.replace("\n", "\r")
            onRawBytes(normalized.toByteArray(StandardCharsets.UTF_8))
            return
        }
        val out = ArrayList<Byte>(text.length * 2)
        var i = 0
        while (i < text.length) {
            val cp = text.codePointAt(i)
            val bytes = encodeCodePoint(cp, ctrlDown && i == 0, altDown && i == 0)
            for (b in bytes) out.add(b)
            i += Character.charCount(cp)
        }
        consumeLatchedModifiers()
        if (out.isNotEmpty()) {
            onRawBytes(out.toByteArray())
        }
    }

    companion object {
        fun encodeCodePoint(codePoint: Int, ctrlDown: Boolean, altDown: Boolean): ByteArray {
            if (codePoint == '\n'.code) {
                return byteArrayOf('\r'.code.toByte())
            }
            var effective = codePoint
            if (ctrlDown) {
                effective = when {
                    effective in 'a'.code..'z'.code -> effective - 'a'.code + 1
                    effective in 'A'.code..'Z'.code -> effective - 'A'.code + 1
                    effective == ' '.code || effective == '2'.code || effective == '@'.code -> 0
                    effective == '['.code || effective == '3'.code -> 27
                    effective == '\\'.code || effective == '4'.code -> 28
                    effective == ']'.code || effective == '5'.code -> 29
                    effective == '^'.code || effective == '6'.code -> 30
                    effective == '_'.code || effective == '7'.code || effective == '/'.code -> 31
                    effective == '8'.code -> 127
                    else -> effective
                }
            }
            val payload = String(Character.toChars(effective)).toByteArray(StandardCharsets.UTF_8)
            return if (altDown) {
                byteArrayOf(0x1B) + payload
            } else {
                payload
            }
        }
    }
}

// TerminalView also sends scroll, selection and autofill through a local PTY.
// Only the renderer is session-independent; remote input goes through the sink.
internal class RemoteTerminalCanvas(context: Context) : View(context) {
    private val monoTypeface: Typeface = loadTerminalTypeface(context)
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { typeface = monoTypeface }
    private val measurePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { typeface = monoTypeface }
    private val horizontalPadPx = dpToPx(context, 8f)
    private val topPadPx = dpToPx(context, 4f)
    private var renderer: TerminalRenderer? = null
    private var emulator: TerminalEmulator? = null
    private var lastRevision = -1L
    private var lastColumns = 0
    private var lastRows = 0
    private var lastAlternate = false
    private var cellWidth = 1f
    private var lineHeight = 1
    private var inset = 0
    private var xOffset = 0f
    private var panned = false
    private var manualRowsBack: Float? = null
    private var lastReportedScrolledBack = false
    private var fit = false
    private var fontSp = 0
    private var baseFontPx = 0
    private var renderedPx = 0
    private var accumulatedScale = 1f
    private var selectionStart: Point? = null
    private var selectionEnd: Point? = null
    private var actionMode: ActionMode? = null
    var onScaleFont: (Int) -> Unit = {}
    var onGrid: (Int, Int) -> Unit = { _, _ -> }
    var onScrollKeys: (ByteArray) -> Unit = {}
    var onScrolledBackChanged: (Boolean) -> Unit = {}
    var canWrite = false

    private val scale = ScaleGestureDetector(context, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
        override fun onScale(detector: ScaleGestureDetector): Boolean {
            accumulatedScale *= detector.scaleFactor
            val next = (fontSp * accumulatedScale).roundToInt()
                .coerceIn(AppPreferences.MIN_FONT_SIZE_SP, AppPreferences.MAX_FONT_SIZE_SP)
            if (next != fontSp) {
                accumulatedScale = 1f
                onScaleFont(next)
            }
            return true
        }
    })

    private val gestures = GestureDetector(context, object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(e: MotionEvent): Boolean {
            actionMode?.finish()
            return true
        }

        override fun onSingleTapUp(e: MotionEvent): Boolean {
            val term = emulator ?: return false
            if (term.isMouseTrackingActive && canWrite) {
                val cell = cellAt(e)
                term.sendMouseEvent(TerminalEmulator.MOUSE_LEFT_BUTTON, cell.x + 1, cell.y + 1, true)
                term.sendMouseEvent(TerminalEmulator.MOUSE_LEFT_BUTTON, cell.x + 1, cell.y + 1, false)
            }
            return performClick()
        }

        override fun onScroll(e1: MotionEvent?, e2: MotionEvent, dx: Float, dy: Float): Boolean {
            if (scale.isInProgress || e2.pointerCount > 1) return true
            if (abs(dx) > abs(dy)) {
                val next = (xOffset + dx).coerceIn(0f, maxX())
                if (next != xOffset) {
                    xOffset = next
                    panned = true
                    notifyScrollState()
                }
                invalidate()
            } else {
                scrollRows(e2, dy / lineHeight)
            }
            return true
        }

        override fun onLongPress(e: MotionEvent) {
            selectionStart = cellAt(e)
            selectionEnd = cellAt(e)
            performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
            invalidate()
        }
    })

    private var wheelRemainder = 0f

    fun scrollToBottom() {
        manualRowsBack = null
        panned = false
        xOffset = 0f
        emulator?.let { followCursor(it) }
        notifyScrollState()
        invalidate()
    }

    private fun notifyScrollState() {
        val scrolledBack = panned || manualRowsBack != null
        if (lastReportedScrolledBack != scrolledBack) {
            lastReportedScrolledBack = scrolledBack
            onScrolledBackChanged(scrolledBack)
        }
    }

    private fun scrollRows(event: MotionEvent, delta: Float) {
        val term = emulator ?: return
        val overflow = overflowRows(term)
        if (canWrite && overflow == 0 && (term.isMouseTrackingActive || term.isAlternateBufferActive)) {
            wheelRemainder += delta
            val count = wheelRemainder.toInt()
            wheelRemainder -= count
            if (count == 0) return
            val up = count < 0
            if (term.isMouseTrackingActive) {
                val cell = cellAt(event)
                val button = if (up) TerminalEmulator.MOUSE_WHEELUP_BUTTON else TerminalEmulator.MOUSE_WHEELDOWN_BUTTON
                repeat(abs(count)) { term.sendMouseEvent(button, cell.x + 1, cell.y + 1, true) }
            } else {
                val code = KeyHandler.getCode(
                    if (up) KeyEvent.KEYCODE_DPAD_UP else KeyEvent.KEYCODE_DPAD_DOWN,
                    0, term.isCursorKeysApplicationMode, term.isKeypadApplicationMode,
                )
                if (code != null) onScrollKeys(code.repeat(abs(count)).toByteArray())
            }
        } else {
            val next = (rowsBack(term) - delta).coerceIn(0f, (overflow + term.screen.activeTranscriptRows).toFloat())
            manualRowsBack = next.takeUnless { it == 0f && defaultRowsBack(term) == 0 }
            notifyScrollState()
            invalidate()
        }
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (event.actionMasked != MotionEvent.ACTION_SCROLL) return super.onGenericMotionEvent(event)
        scrollRows(event, -3f * event.getAxisValue(MotionEvent.AXIS_VSCROLL))
        return true
    }

    private fun cellAt(e: MotionEvent): Point {
        val term = emulator ?: return Point()
        return Point(
            ((xOffset + e.x - horizontalPadPx) / cellWidth).toInt().coerceIn(0, term.mColumns - 1),
            (((e.y - topPadPx - inset) / lineHeight).toInt() + topRow(term))
                .coerceIn(-term.screen.activeTranscriptRows, term.mRows - 1),
        )
    }

    override fun performClick(): Boolean = super.performClick()

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (event.actionMasked == MotionEvent.ACTION_DOWN) {
            accumulatedScale = 1f
            wheelRemainder = 0f
        }
        scale.onTouchEvent(event)
        gestures.onTouchEvent(event)
        if (selectionStart != null) {
            when (event.actionMasked) {
                MotionEvent.ACTION_MOVE -> selectionEnd = cellAt(event)
                MotionEvent.ACTION_UP -> {
                    actionMode = startActionMode(copySelection, ActionMode.TYPE_FLOATING)
                    if (actionMode == null) clearSelection()
                }
                MotionEvent.ACTION_CANCEL -> clearSelection()
            }
            invalidate()
        }
        return true
    }

    private fun clearSelection() {
        selectionStart = null
        selectionEnd = null
        actionMode = null
        invalidate()
    }

    private val copySelection = object : ActionMode.Callback {
        override fun onCreateActionMode(mode: ActionMode, menu: Menu): Boolean {
            menu.add(android.R.string.copy).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
            return true
        }

        override fun onPrepareActionMode(mode: ActionMode, menu: Menu) = false
        override fun onDestroyActionMode(mode: ActionMode) = clearSelection()

        override fun onActionItemClicked(mode: ActionMode, item: MenuItem): Boolean {
            val text = selectedText() ?: return false
            context.getSystemService(ClipboardManager::class.java)
                ?.setPrimaryClip(ClipData.newPlainText("Terminal", text))
            mode.finish()
            return true
        }
    }

    internal fun selectedText(): String? {
        val first = selectionStart ?: return null
        val last = selectionEnd ?: return null
        val (a, b) = if (reversed(first, last)) last to first else first to last
        return emulator?.getSelectedText(a.x, a.y, b.x, b.y)
    }

    internal fun topLine(): String? = emulator?.let { term ->
        topRow(term).let { term.getSelectedText(0, it, term.mColumns - 1, it) }
    }

    private fun reversed(a: Point, b: Point) = a.y > b.y || (a.y == b.y && a.x > b.x)
    private fun contentWidth() = (width - 2 * horizontalPadPx).coerceAtLeast(1)
    // Until the host acknowledges a fit request, the desktop grid can still be wider.
    private fun maxX() = ((emulator?.mColumns ?: 0) * cellWidth - contentWidth()).coerceAtLeast(0f)
    private fun overflowRows(term: TerminalEmulator) =
        (term.mRows - ((height - topPadPx - inset) / lineHeight).coerceAtLeast(1)).coerceAtLeast(0)

    // Keep the prompt and up to two lines of TUI footer above the keyboard.
    private fun defaultRowsBack(term: TerminalEmulator): Int {
        val overflow = overflowRows(term)
        val below = minOf(2, (term.mRows - overflow) / 4)
        return (term.mRows - 1 - term.cursorRow - below).coerceIn(0, overflow)
    }

    private fun rowsBack(term: TerminalEmulator) = manualRowsBack ?: defaultRowsBack(term).toFloat()

    private fun followCursor(term: TerminalEmulator) {
        val limit = maxX()
        xOffset = xOffset.coerceAtMost(limit)
        if (limit == 0f) panned = false
        if (limit == 0f || panned || manualRowsBack != null || selectionStart != null ||
            !term.shouldCursorBeVisible()
        ) return
        val left = term.cursorCol * cellWidth
        val right = left + cellWidth
        val margin = minOf(cellWidth * 2, contentWidth() / 4f)
        xOffset = when {
            left < xOffset -> (left - margin).coerceAtLeast(0f)
            right > xOffset + contentWidth() -> (right - contentWidth() + margin).coerceAtMost(limit)
            else -> xOffset
        }
    }

    private fun topRow(term: TerminalEmulator) =
        (overflowRows(term) - rowsBack(term).toInt()).coerceAtLeast(-term.screen.activeTranscriptRows)

    internal fun currentRenderedFontPx(): Int = renderedPx

    private fun computeEffectiveFontPx(basePx: Int, mobileFit: Boolean, cols: Int): Int {
        if (mobileFit || cols <= 0 || width <= 2 * horizontalPadPx) return basePx
        val availWidth = contentWidth().toFloat()
        measurePaint.textSize = basePx.toFloat()
        val baseCellWidth = measurePaint.measureText("X").coerceAtLeast(1f)
        val naturalWidth = cols * baseCellWidth
        if (naturalWidth >= availWidth) return basePx

        // In FOLLOW_DESKTOP mode, when a narrow desktop split pane leaves unused right margin,
        // natively scale the font up (capped at 1.45x / MAX_FONT_SIZE_SP) so text fills the width crisply.
        val maxPx = minOf(
            spToPx(context, AppPreferences.MAX_FONT_SIZE_SP),
            (basePx * 1.45f).toInt().coerceAtLeast(basePx),
        )
        var candidate = (basePx * (availWidth / naturalWidth)).toInt().coerceIn(basePx, maxPx)
        while (candidate > basePx) {
            measurePaint.textSize = candidate.toFloat()
            if (cols * measurePaint.measureText("X") <= availWidth) break
            candidate--
        }
        return candidate
    }

    private fun applyFontMetrics(sp: Int, targetPx: Int, mobileFit: Boolean) {
        fontSp = sp
        renderedPx = targetPx
        paint.textSize = targetPx.toFloat()
        cellWidth = paint.measureText("X").coerceAtLeast(1f)
        lineHeight = ceil(paint.fontSpacing).toInt().coerceAtLeast(1)
        inset = lineHeight + ceil(paint.ascent()).toInt()
        renderer = TerminalRenderer(targetPx, monoTypeface)
        fit = mobileFit
    }

    fun update(term: TerminalEmulator, revision: Long, sp: Int, mobileFit: Boolean) {
        // Streaming revisions don't change font metrics. Width changes are handled in onSizeChanged.
        val basePx = spToPx(context, sp)
        val targetPx = if (basePx != baseFontPx || mobileFit != fit || lastColumns != term.mColumns) {
            baseFontPx = basePx
            computeEffectiveFontPx(basePx, mobileFit, term.mColumns)
        } else renderedPx
        val metricsChanged = fontSp != sp || renderedPx != targetPx || fit != mobileFit
        if (metricsChanged) {
            applyFontMetrics(sp, targetPx, mobileFit)
            reportGrid()
        }
        val sameGrid = emulator === term && lastColumns == term.mColumns &&
            lastRows == term.mRows && lastAlternate == term.isAlternateBufferActive
        if (!sameGrid) {
            emulator = term
            lastColumns = term.mColumns
            lastRows = term.mRows
            lastAlternate = term.isAlternateBufferActive
            xOffset = 0f
            panned = false
            manualRowsBack = null
        }
        if (!sameGrid || metricsChanged) endSelection()
        if (lastRevision != revision) {
            lastRevision = revision
            if (sameGrid) followContent(term, term.scrollCounter)
            term.clearScrollCounter()
        }
        followCursor(term)
        notifyScrollState()
        invalidate()
    }

    /** Keep the selection and a scrolled-back view on the same text as output arrives. */
    private fun followContent(term: TerminalEmulator, scrolled: Int) {
        val history = term.screen.activeTranscriptRows
        val back = manualRowsBack
        // Zero means the bottom, which should keep showing new output. The
        // alternate screen has no history for a scrolled row to move into.
        if (back != null && back > 0f && !term.isAlternateBufferActive) {
            manualRowsBack = (back + scrolled).coerceAtMost((overflowRows(term) + history).toFloat())
        }
        val start = selectionStart ?: return
        val end = selectionEnd ?: return
        start.y -= scrolled
        end.y -= scrolled
        if (minOf(start.y, end.y) < -history) endSelection()
    }

    private fun endSelection() {
        actionMode?.finish()
        clearSelection()
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        val term = emulator
        if (term != null && w != oldw && !fit) {
            val targetPx = computeEffectiveFontPx(baseFontPx, false, term.mColumns)
            if (targetPx != renderedPx) {
                applyFontMetrics(fontSp, targetPx, false)
                endSelection()
                invalidate()
            }
        }
        term?.let { followCursor(it) }
        notifyScrollState()
        reportGrid()
    }

    private fun reportGrid() {
        if (fit && width > 2 * horizontalPadPx && height > topPadPx + inset) {
            onGrid(
                (contentWidth() / cellWidth).toInt().coerceAtLeast(RemoteTerminalBridge.MIN_COLS),
                ((height - topPadPx - inset) / lineHeight).coerceAtLeast(RemoteTerminalBridge.MIN_ROWS),
            )
        }
    }

    override fun onDraw(canvas: Canvas) {
        canvas.drawColor(RemoteTerminalBridge.TERMINAL_BG_ARGB)
        val term = emulator ?: return
        val top = topRow(term)
        canvas.save()
        canvas.translate(horizontalPadPx - xOffset, topPadPx - top.coerceAtLeast(0) * lineHeight.toFloat())
        val a = selectionStart
        val b = selectionEnd
        val reverse = a != null && b != null && reversed(a, b)
        val first = if (reverse) b else a
        val last = if (reverse) a else b
        renderer?.render(
            term,
            canvas,
            top.coerceAtMost(0),
            first?.y ?: -1,
            last?.y ?: -1,
            first?.x ?: -1,
            last?.x ?: -1,
        )
        canvas.restore()
    }
}

private class RemoteTerminalContainer(context: Context) : FrameLayout(context) {
    val terminal = RemoteTerminalCanvas(context)
    val sink = DirectPtyInputSinkView(context)
    private val keyboard = context.getSystemService(InputMethodManager::class.java)
    var lastJumpToBottomToken = 0

    init {
        setBackgroundColor(RemoteTerminalBridge.TERMINAL_BG_ARGB)
        addView(terminal, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        addView(sink, LayoutParams(1, 1))
        terminal.setOnClickListener { if (sink.inputEnabled) showKeyboard() }
    }

    fun showKeyboard() {
        sink.requestFocus()
        keyboard?.showSoftInput(sink, InputMethodManager.SHOW_IMPLICIT)
    }

    fun releaseKeyboard() {
        if (!sink.hasFocus()) return
        keyboard?.hideSoftInputFromWindow(windowToken, 0)
        sink.clearFocus()
    }
}

@Composable
fun TerminalCanvasView(
    bridge: RemoteTerminalBridge,
    baseFontSizeSp: Int,
    displayMode: TerminalDisplayMode,
    inputMode: TerminalInputMode,
    canWrite: Boolean,
    ctrlLatched: Boolean,
    altLatched: Boolean,
    onConsumeLatchedModifiers: () -> Unit,
    onSendRawBytes: (ByteArray) -> Unit,
    onMobileFitGridChanged: (cols: Int, rows: Int) -> Unit,
    onFontSizeScaled: (Int) -> Unit,
    modifier: Modifier = Modifier,
    jumpToBottomToken: Int = 0,
    onScrolledBackChanged: (Boolean) -> Unit = {},
) {
    // Subscribe in the view update so streaming output doesn't recompose the input dock.
    val revision = bridge.revision.collectAsStateWithLifecycle()
    AndroidView(
        modifier = modifier,
        factory = { context -> RemoteTerminalContainer(context) },
        onRelease = { it.releaseKeyboard() },
        update = { container ->
            val sink = container.sink
            val enabled = inputMode == TerminalInputMode.DIRECT_PTY && canWrite
            sink.readCtrl = { ctrlLatched }
            sink.readAlt = { altLatched }
            sink.consumeLatchedModifiers = onConsumeLatchedModifiers
            sink.isCursorKeysAppMode = { bridge.cursorKeysAppMode.value }
            sink.isKeypadAppMode = { bridge.keypadAppMode.value }
            sink.onRawBytes = { if (canWrite) onSendRawBytes(it) }
            if (sink.inputEnabled != enabled) {
                sink.inputEnabled = enabled
                if (enabled) {
                    container.post { if (sink.isAttachedToWindow && sink.inputEnabled) container.showKeyboard() }
                } else {
                    container.releaseKeyboard()
                }
            }
            if (container.lastJumpToBottomToken != jumpToBottomToken) {
                container.lastJumpToBottomToken = jumpToBottomToken
                container.terminal.scrollToBottom()
            }
            container.terminal.apply {
                this.canWrite = canWrite
                onScrollKeys = sink.onRawBytes
                onGrid = onMobileFitGridChanged
                onScaleFont = onFontSizeScaled
                this.onScrolledBackChanged = onScrolledBackChanged
                update(bridge.emulator, revision.value, baseFontSizeSp, displayMode == TerminalDisplayMode.MOBILE_FIT)
            }
        },
    )
}

private fun loadTerminalTypeface(context: Context): Typeface {
    return runCatching {
        ResourcesCompat.getFont(context, R.font.jetbrains_mono_regular)
    }.getOrNull() ?: Typeface.MONOSPACE
}

private fun dpToPx(context: Context, dp: Float): Int {
    return TypedValue.applyDimension(
        TypedValue.COMPLEX_UNIT_DIP,
        dp,
        context.resources.displayMetrics,
    ).roundToInt()
}

private fun spToPx(context: Context, sp: Int): Int {
    return TypedValue.applyDimension(
        TypedValue.COMPLEX_UNIT_SP,
        sp.toFloat(),
        context.resources.displayMetrics,
    ).roundToInt().coerceAtLeast(12)
}
