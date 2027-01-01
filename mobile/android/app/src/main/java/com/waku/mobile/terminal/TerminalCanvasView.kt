package com.waku.mobile.terminal

import android.content.Context
import android.graphics.Paint
import android.graphics.Typeface
import android.text.InputType
import android.util.Log
import android.util.TypedValue
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.viewinterop.AndroidView
import com.termux.terminal.KeyHandler
import com.termux.terminal.TerminalSession
import com.termux.view.TerminalView
import com.termux.view.TerminalViewClient
import com.waku.mobile.data.AppPreferences
import com.waku.mobile.data.TerminalDisplayMode
import com.waku.mobile.data.TerminalInputMode
import java.nio.charset.StandardCharsets
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.roundToInt

/**
 * Hidden focusable input sink used in **Direct PTY Keyboard Mode** so soft keyboard IME
 * commits, backspaces, and hardware key events are converted straight into PTY byte sequences
 * (respecting latched Ctrl/Alt modifiers and Termux [KeyHandler] escape codes) without
 * requiring a local `TerminalSession` subprocess.
 */
private class DirectPtyInputSinkView(
    context: Context,
) : View(context) {

    var onRawBytes: (ByteArray) -> Unit = {}
    var readCtrl: () -> Boolean = { false }
    var readAlt: () -> Boolean = { false }
    var consumeLatchedModifiers: () -> Unit = {}
    var isCursorKeysAppMode: () -> Boolean = { false }
    var isKeypadAppMode: () -> Boolean = { false }
    var inputEnabled: Boolean = true

    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    override fun onCheckIsTextEditor(): Boolean = inputEnabled

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        outAttrs.inputType = InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or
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
                val count = beforeLength.coerceAtLeast(1)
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
        if (unicode != 0) {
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

/**
 * Container combining Termux [TerminalView] inside a [HorizontalScrollView] (for Follow Desktop
 * horizontal panning when desktop columns exceed mobile viewport width) alongside the
 * [DirectPtyInputSinkView] for Direct PTY soft/hardware keyboard capture.
 */
private class RemoteTerminalContainer(context: Context) : FrameLayout(context) {
    val horizontalScroller = HorizontalScrollView(context).apply {
        isHorizontalScrollBarEnabled = true
        isFillViewport = true
        setBackgroundColor(0xFF0B0F14.toInt())
    }

    val terminalView = TerminalView(context, null).apply {
        setBackgroundColor(0xFF0B0F14.toInt())
        setTypeface(Typeface.MONOSPACE)
        isFocusable = true
        isFocusableInTouchMode = true
    }

    val directInputSink = DirectPtyInputSinkView(context)

    var onMeasuredGrid: ((cols: Int, rows: Int) -> Unit)? = null
    private var lastTextSizePx: Int = 0
    private var lastFollowDesktop: Boolean = true
    private var lastCols: Int = RemoteTerminalBridge.DEFAULT_COLS

    init {
        setBackgroundColor(0xFF0B0F14.toInt())
        horizontalScroller.addView(
            terminalView,
            LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT),
        )
        addView(
            horizontalScroller,
            LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT),
        )
        // 1x1 transparent input sink for Direct PTY keyboard IME
        addView(directInputSink, LayoutParams(1, 1))
    }

    fun applyLayoutMetrics(
        textSizePx: Int,
        followDesktop: Boolean,
        emulatorCols: Int,
    ) {
        val textChanged = textSizePx != lastTextSizePx
        lastTextSizePx = textSizePx
        lastFollowDesktop = followDesktop
        lastCols = emulatorCols

        if (textChanged) {
            terminalView.setTextSize(textSizePx)
        }

        val viewportWidth = width
        val viewportHeight = height
        if (viewportWidth <= 0 || viewportHeight <= 0) return

        val (cellWidth, lineSpacing) = measureMonoCell(textSizePx)
        val desiredWidth = if (followDesktop) {
            val contentWidth = ceil(emulatorCols * cellWidth).toInt() + 16
            max(viewportWidth, contentWidth)
        } else {
            viewportWidth
        }

        val lp = terminalView.layoutParams
        if (lp.width != desiredWidth || lp.height != viewportHeight) {
            lp.width = desiredWidth
            lp.height = viewportHeight
            terminalView.layoutParams = lp
        }

        if (!followDesktop && cellWidth > 0f && lineSpacing > 0) {
            val fitCols = max(RemoteTerminalBridge.MIN_COLS, (viewportWidth / cellWidth).toInt())
            val fitRows = max(RemoteTerminalBridge.MIN_ROWS, (viewportHeight / lineSpacing))
            onMeasuredGrid?.invoke(fitCols, fitRows)
        }
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        if (w > 0 && h > 0 && lastTextSizePx > 0) {
            post { applyLayoutMetrics(lastTextSizePx, lastFollowDesktop, lastCols) }
        }
    }

    fun showDirectKeyboard() {
        directInputSink.requestFocus()
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
        imm?.showSoftInput(directInputSink, InputMethodManager.SHOW_IMPLICIT)
    }

    fun hideDirectKeyboard() {
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
        imm?.hideSoftInputFromWindow(windowToken, 0)
    }

    companion object {
        private fun measureMonoCell(textSizePx: Int): Pair<Float, Int> {
            val paint = Paint().apply {
                typeface = Typeface.MONOSPACE
                isAntiAlias = true
                textSize = textSizePx.toFloat()
            }
            val width = paint.measureText("X").coerceAtLeast(4f)
            val lineSpacing = ceil(paint.fontSpacing.toDouble()).toInt().coerceAtLeast(8)
            return width to lineSpacing
        }
    }
}

/**
 * Compose wrapper around Termux [TerminalView] connected to [RemoteTerminalBridge].
 *
 * - **Follow Desktop mode**: preserves desktop PTY column count, enables horizontal panning via
 *   [HorizontalScrollView] and pinch-to-zoom font scaling.
 * - **Mobile Fit mode**: computes `(cols, rows)` from the measured viewport and invokes
 *   [onMobileFitGridChanged] so the caller can issue `resizeTerminal(..., takeover = true)`.
 * - **Direct PTY mode**: taps focus [DirectPtyInputSinkView] to send live keystrokes directly to
 *   the remote PTY; hardware keyboard events also dispatch via Termux [KeyHandler].
 */
@Composable
fun TerminalCanvasView(
    bridge: RemoteTerminalBridge,
    revision: Long,
    emulatorCols: Int,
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
) {
    var scaleFactor by remember { mutableFloatStateOf(1.0f) }
    val currentDisplayMode by rememberUpdatedState(displayMode)
    val currentInputMode by rememberUpdatedState(inputMode)
    val currentCanWrite by rememberUpdatedState(canWrite)
    val currentCtrl by rememberUpdatedState(ctrlLatched)
    val currentAlt by rememberUpdatedState(altLatched)
    val currentConsumeModifiers by rememberUpdatedState(onConsumeLatchedModifiers)
    val currentSendBytes by rememberUpdatedState(onSendRawBytes)
    val currentFitGridChanged by rememberUpdatedState(onMobileFitGridChanged)
    val currentFontSizeSp by rememberUpdatedState(baseFontSizeSp)
    val currentOnFontScaled by rememberUpdatedState(onFontSizeScaled)

    var containerRef by remember { mutableStateOf<RemoteTerminalContainer?>(null) }

    LaunchedEffect(inputMode, canWrite) {
        val container = containerRef ?: return@LaunchedEffect
        if (inputMode == TerminalInputMode.DIRECT_PTY && canWrite) {
            container.showDirectKeyboard()
        } else if (inputMode == TerminalInputMode.COMPOSER) {
            container.directInputSink.clearFocus()
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            containerRef?.hideDirectKeyboard()
        }
    }

    AndroidView(
        modifier = modifier,
        factory = { context ->
            RemoteTerminalContainer(context).also { container ->
                containerRef = container
                val tv = container.terminalView
                val sink = container.directInputSink

                sink.onRawBytes = { bytes ->
                    if (currentCanWrite) currentSendBytes(bytes)
                }
                sink.readCtrl = { currentCtrl }
                sink.readAlt = { currentAlt }
                sink.consumeLatchedModifiers = { currentConsumeModifiers() }
                sink.isCursorKeysAppMode = { bridge.cursorKeysAppMode.value }
                sink.isKeypadAppMode = { bridge.keypadAppMode.value }

                tv.setTerminalViewClient(
                    object : TerminalViewClient {
                        override fun onScale(scale: Float): Float {
                            val accumulated = scaleFactor * scale
                            if (accumulated < 0.9f || accumulated > 1.1f) {
                                val nextSp = (currentFontSizeSp * accumulated)
                                    .roundToInt()
                                    .coerceIn(
                                        AppPreferences.MIN_FONT_SIZE_SP,
                                        AppPreferences.MAX_FONT_SIZE_SP,
                                    )
                                if (nextSp != currentFontSizeSp) {
                                    currentOnFontScaled(nextSp)
                                }
                                scaleFactor = 1.0f
                                return 1.0f
                            }
                            scaleFactor = accumulated
                            return accumulated
                        }

                        override fun onSingleTapUp(e: MotionEvent?) {
                            if (currentInputMode == TerminalInputMode.DIRECT_PTY && currentCanWrite) {
                                container.showDirectKeyboard()
                            }
                        }

                        override fun shouldBackButtonBeMappedToEscape(): Boolean = false
                        override fun shouldEnforceCharBasedInput(): Boolean = true
                        override fun shouldUseCtrlSpaceWorkaround(): Boolean = false
                        override fun isTerminalViewSelected(): Boolean =
                            currentInputMode == TerminalInputMode.DIRECT_PTY && currentCanWrite

                        override fun copyModeChanged(copyMode: Boolean) = Unit

                        override fun onKeyDown(
                            keyCode: Int,
                            e: KeyEvent?,
                            session: TerminalSession?,
                        ): Boolean {
                            if (!currentCanWrite || e == null) return false
                            return sink.handleDirectKeyDown(keyCode, e)
                        }

                        override fun onKeyUp(keyCode: Int, e: KeyEvent?): Boolean = false

                        override fun onLongPress(event: MotionEvent?): Boolean {
                            // Allow Termux built-in long-press text selection handles
                            return false
                        }

                        override fun readControlKey(): Boolean = currentCtrl
                        override fun readAltKey(): Boolean = currentAlt
                        override fun readShiftKey(): Boolean = false
                        override fun readFnKey(): Boolean = false

                        override fun onCodePoint(
                            codePoint: Int,
                            ctrlDown: Boolean,
                            session: TerminalSession?,
                        ): Boolean {
                            if (!currentCanWrite) return true
                            val bytes = DirectPtyInputSinkView.encodeCodePoint(
                                codePoint = codePoint,
                                ctrlDown = ctrlDown || currentCtrl,
                                altDown = currentAlt,
                            )
                            currentConsumeModifiers()
                            if (bytes.isNotEmpty()) currentSendBytes(bytes)
                            return true
                        }

                        override fun onEmulatorSet() = Unit
                        override fun logError(tag: String?, message: String?) {
                            Log.e(tag ?: TAG, message.orEmpty())
                        }
                        override fun logWarn(tag: String?, message: String?) {
                            Log.w(tag ?: TAG, message.orEmpty())
                        }
                        override fun logInfo(tag: String?, message: String?) {
                            Log.i(tag ?: TAG, message.orEmpty())
                        }
                        override fun logDebug(tag: String?, message: String?) {
                            Log.d(tag ?: TAG, message.orEmpty())
                        }
                        override fun logVerbose(tag: String?, message: String?) {
                            Log.v(tag ?: TAG, message.orEmpty())
                        }
                        override fun logStackTraceWithMessage(
                            tag: String?,
                            message: String?,
                            e: Exception?,
                        ) {
                            Log.e(tag ?: TAG, message.orEmpty(), e)
                        }
                        override fun logStackTrace(tag: String?, e: Exception?) {
                            Log.e(tag ?: TAG, "TerminalView error", e)
                        }
                    },
                )

                val px = spToPx(context, baseFontSizeSp)
                tv.setTextSize(px)
                tv.mEmulator = bridge.emulator
                tv.onScreenUpdated()
            }
        },
        update = { container ->
            // Read revision so Compose triggers update whenever bridge receives new output
            @Suppress("UNUSED_VARIABLE")
            val currentRevision = revision

            val tv = container.terminalView
            val sink = container.directInputSink
            sink.inputEnabled = inputMode == TerminalInputMode.DIRECT_PTY && canWrite

            container.onMeasuredGrid = { cols, rows ->
                if (currentDisplayMode == TerminalDisplayMode.MOBILE_FIT) {
                    currentFitGridChanged(cols, rows)
                }
            }

            val px = spToPx(container.context, baseFontSizeSp)
            val followDesktop = displayMode == TerminalDisplayMode.FOLLOW_DESKTOP
            container.applyLayoutMetrics(
                textSizePx = px,
                followDesktop = followDesktop,
                emulatorCols = emulatorCols,
            )

            if (tv.mEmulator !== bridge.emulator) {
                tv.mEmulator = bridge.emulator
            }
            tv.onScreenUpdated()
        },
    )
}

private const val TAG = "TerminalCanvasView"

private fun spToPx(context: Context, sp: Int): Int {
    return TypedValue.applyDimension(
        TypedValue.COMPLEX_UNIT_SP,
        sp.toFloat(),
        context.resources.displayMetrics,
    ).roundToInt().coerceAtLeast(12)
}
