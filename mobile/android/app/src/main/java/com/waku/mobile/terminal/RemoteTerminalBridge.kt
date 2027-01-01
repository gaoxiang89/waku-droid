package com.waku.mobile.terminal

import android.util.Log
import androidx.annotation.MainThread
import com.termux.terminal.TerminalEmulator
import com.termux.terminal.TerminalOutput
import com.termux.terminal.TerminalSession
import com.termux.terminal.TerminalSessionClient
import com.termux.terminal.TextStyle
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.flow
import java.io.ByteArrayOutputStream

/**
 * Stateful streaming filter that removes unsupported Kitty Keyboard Protocol CSI sequences
 * (`ESC [ (=|>|<|?) [0-9;]* u`, e.g. `\u001b[=5;1u`) before feeding Termux's [TerminalEmulator],
 * preventing stray `5;1u` artifacts on modern CLI agents without touching standard DEC/CSI codes.
 */
internal class KittyKeyboardSanitizer {
    private enum class State { GROUND, ESC, CSI_START, KITTY_PARAMS }

    private var state = State.GROUND
    private val pending = ByteArray(32)
    private var pendingLen = 0

    fun reset() {
        state = State.GROUND
        pendingLen = 0
    }

    fun filter(input: ByteArray): ByteArray {
        if (input.isEmpty()) return input
        var out: ByteArrayOutputStream? = null

        fun ensureOut(copiedUpTo: Int): ByteArrayOutputStream {
            val existing = out
            if (existing != null) return existing
            val created = ByteArrayOutputStream(input.size + pendingLen)
            if (copiedUpTo > 0) created.write(input, 0, copiedUpTo)
            out = created
            return created
        }

        fun flushPending(stream: ByteArrayOutputStream) {
            if (pendingLen > 0) {
                stream.write(pending, 0, pendingLen)
                pendingLen = 0
            }
        }

        for (i in input.indices) {
            val b = input[i]
            val c = b.toInt() and 0xFF
            when (state) {
                State.GROUND -> {
                    if (c == 0x1B) {
                        ensureOut(i)
                        pending[0] = b
                        pendingLen = 1
                        state = State.ESC
                    } else {
                        out?.write(c)
                    }
                }

                State.ESC -> {
                    val stream = ensureOut(i)
                    if (c == '['.code) {
                        pending[pendingLen++] = b
                        state = State.CSI_START
                    } else if (c == 0x1B) {
                        flushPending(stream)
                        pending[0] = b
                        pendingLen = 1
                        state = State.ESC
                    } else {
                        flushPending(stream)
                        stream.write(c)
                        state = State.GROUND
                    }
                }

                State.CSI_START -> {
                    val stream = ensureOut(i)
                    if (c == '='.code || c == '>'.code || c == '<'.code || c == '?'.code) {
                        pending[pendingLen++] = b
                        state = State.KITTY_PARAMS
                    } else {
                        flushPending(stream)
                        stream.write(c)
                        state = State.GROUND
                    }
                }

                State.KITTY_PARAMS -> {
                    val stream = ensureOut(i)
                    if (c == 'u'.code) {
                        // Drop complete Kitty keyboard protocol sequence
                        pendingLen = 0
                        state = State.GROUND
                    } else if ((c in '0'.code..'9'.code || c == ';'.code) && pendingLen < pending.size) {
                        pending[pendingLen++] = b
                    } else if (c == 0x1B) {
                        flushPending(stream)
                        pending[0] = b
                        pendingLen = 1
                        state = State.ESC
                    } else {
                        flushPending(stream)
                        stream.write(c)
                        state = State.GROUND
                    }
                }
            }
        }

        return out?.toByteArray() ?: input
    }
}

/**
 * Bridges remote PTY snapshot/stream byte chunks from `waku-mobile-core` into a Termux
 * [TerminalEmulator] without spawning any local Android subprocess.
 *
 * The renderer reads mutable Termux rows directly. All access, including resize,
 * must stay on the same thread as Android drawing.
 */
class RemoteTerminalBridge(
    initialCols: Int = DEFAULT_COLS,
    initialRows: Int = DEFAULT_ROWS,
    private val onMouseBytes: (ByteArray) -> Unit = {},
    private val onCopyToClipboard: (String) -> Unit = {},
) {
    private val sanitizer = KittyKeyboardSanitizer()

    private val _cols = MutableStateFlow(initialCols.coerceAtLeast(MIN_COLS))
    val cols: StateFlow<Int> = _cols.asStateFlow()

    private val _rows = MutableStateFlow(initialRows.coerceAtLeast(MIN_ROWS))
    val rows: StateFlow<Int> = _rows.asStateFlow()

    private val _cursorKeysAppMode = MutableStateFlow(false)
    val cursorKeysAppMode: StateFlow<Boolean> = _cursorKeysAppMode.asStateFlow()

    private val _keypadAppMode = MutableStateFlow(false)
    val keypadAppMode: StateFlow<Boolean> = _keypadAppMode.asStateFlow()

    private val _revision = MutableStateFlow(0L)
    val revision: StateFlow<Long> = _revision.asStateFlow()

    val transcriptText = flow {
        revision.collect {
            emit(extractPlainText())
            // StateFlow conflates intervening output, including the final partial burst.
            delay(250)
        }
    }

    private val sessionClient = object : TerminalSessionClient {
        override fun onTextChanged(changedSession: TerminalSession?) = Unit
        override fun onTitleChanged(changedSession: TerminalSession?) = Unit
        override fun onSessionFinished(finishedSession: TerminalSession?) = Unit
        override fun onCopyTextToClipboard(session: TerminalSession?, text: String?) {
            if (!text.isNullOrEmpty()) onCopyToClipboard(text)
        }
        override fun onPasteTextFromClipboard(session: TerminalSession?) = Unit
        override fun onBell(session: TerminalSession?) = Unit
        override fun onColorsChanged(session: TerminalSession?) = Unit
        override fun onTerminalCursorStateChange(state: Boolean) = Unit
        override fun getTerminalCursorStyle(): Int = DEFAULT_CURSOR_STYLE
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
        override fun logStackTraceWithMessage(tag: String?, message: String?, e: Exception?) {
            Log.e(tag ?: TAG, message.orEmpty(), e)
        }
        override fun logStackTrace(tag: String?, e: Exception?) {
            Log.e(tag ?: TAG, "Terminal emulator error", e)
        }
    }

    // The daemon's shadow terminal already answers device, mode and color queries.
    // Termux also routes user mouse events through write(), so silence only the
    // synchronous replies generated while consuming remote output (including replay).
    private var parsingOutput = false
    private val terminalOutput = object : TerminalOutput() {
        override fun write(data: ByteArray, offset: Int, count: Int) {
            if (parsingOutput || count <= 0) return
            val slice = data.copyOfRange(offset, (offset + count).coerceAtMost(data.size))
            onMouseBytes(slice)
        }

        override fun titleChanged(oldTitle: String?, newTitle: String?) = Unit

        override fun onCopyTextToClipboard(text: String?) {
            if (!text.isNullOrEmpty()) onCopyToClipboard(text)
        }

        override fun onPasteTextFromClipboard() = Unit
        override fun onBell() = Unit
        override fun onColorsChanged() = Unit
    }

    var emulator: TerminalEmulator = createEmulator(
        initialCols.coerceAtLeast(MIN_COLS),
        initialRows.coerceAtLeast(MIN_ROWS),
    )
        private set

    private fun createEmulator(cols: Int, rows: Int): TerminalEmulator {
        val emu = TerminalEmulator(
            terminalOutput,
            cols,
            rows,
            TRANSCRIPT_ROWS,
            sessionClient,
        )
        applyObsidianPalette(emu)
        return emu
    }

    @MainThread
    fun applySnapshot(
        reset: Boolean,
        cols: Int,
        rows: Int,
        data: ByteArray,
    ) {
        val safeCols = cols.coerceIn(MIN_COLS, MAX_COLS)
        val safeRows = rows.coerceIn(MIN_ROWS, MAX_ROWS)
        if (reset) {
            sanitizer.reset()
            emulator = createEmulator(safeCols, safeRows)
        } else if (emulator.mColumns != safeCols || emulator.mRows != safeRows) {
            emulator.resize(safeCols, safeRows)
        }
        consumeOutput(data)
        syncDerivedState()
    }

    @MainThread
    fun appendOutput(data: ByteArray) {
        if (consumeOutput(data)) syncDerivedState()
    }

    private fun consumeOutput(data: ByteArray): Boolean {
        val cleaned = sanitizer.filter(data)
        if (cleaned.isEmpty()) return false
        parsingOutput = true
        try {
            emulator.append(cleaned, cleaned.size)
        } finally {
            parsingOutput = false
        }
        return true
    }

    @MainThread
    fun resize(cols: Int, rows: Int) {
        val safeCols = cols.coerceIn(MIN_COLS, MAX_COLS)
        val safeRows = rows.coerceIn(MIN_ROWS, MAX_ROWS)
        if (emulator.mColumns != safeCols || emulator.mRows != safeRows) {
            emulator.resize(safeCols, safeRows)
            syncDerivedState()
        }
    }

    @MainThread
    fun clear(cols: Int = DEFAULT_COLS, rows: Int = DEFAULT_ROWS) {
        applySnapshot(true, cols, rows, byteArrayOf())
    }

    @MainThread
    private fun extractPlainText(): String = emulator.screen.transcriptTextWithFullLinesJoined.trimEnd()

    private fun syncDerivedState() {
        _cols.value = emulator.mColumns
        _rows.value = emulator.mRows
        _cursorKeysAppMode.value = emulator.isCursorKeysApplicationMode
        _keypadAppMode.value = emulator.isKeypadApplicationMode
        _revision.value = _revision.value + 1L
    }

    companion object {
        private const val TAG = "RemoteTerminalBridge"
        private const val TRANSCRIPT_ROWS = 4000
        private const val DEFAULT_CURSOR_STYLE = 0 // Block cursor
        const val DEFAULT_COLS = 80
        const val DEFAULT_ROWS = 24
        const val MIN_COLS = 16
        const val MAX_COLS = 512
        const val MIN_ROWS = 6
        const val MAX_ROWS = 256

        const val TERMINAL_BG_ARGB = 0xFF0C0F14.toInt()
        private const val TERMINAL_FG_ARGB = 0xFFE6EDF3.toInt()
        private const val TERMINAL_CURSOR_ARGB = 0xFF7AA2F7.toInt()

        // Refined Tokyo Night / Ghostty 16-color ANSI palette matching Obsidian canvas.
        private val OBSIDIAN_ANSI_16 = intArrayOf(
            0xFF151922.toInt(), // 0 black
            0xFFF7768E.toInt(), // 1 red
            0xFF9ECE6A.toInt(), // 2 green
            0xFFE0AF68.toInt(), // 3 yellow
            0xFF7AA2F7.toInt(), // 4 blue
            0xFFBB9AF7.toInt(), // 5 magenta
            0xFF7DCFFF.toInt(), // 6 cyan
            0xFFC0CAF5.toInt(), // 7 white
            0xFF8794AC.toInt(), // 8 bright black (secondary CLI text)
            0xFFFF899D.toInt(), // 9 bright red
            0xFFB9F27C.toInt(), // 10 bright green
            0xFFFFC777.toInt(), // 11 bright yellow
            0xFF8DB0FF.toInt(), // 12 bright blue
            0xFFCDA8FF.toInt(), // 13 bright magenta
            0xFFA4DAFF.toInt(), // 14 bright cyan
            0xFFF0F4FF.toInt(), // 15 bright white
        )

        private fun applyObsidianPalette(emu: TerminalEmulator) {
            val colors = emu.mColors.mCurrentColors
            for (i in OBSIDIAN_ANSI_16.indices) {
                if (i < colors.size) colors[i] = OBSIDIAN_ANSI_16[i]
            }
            if (TextStyle.COLOR_INDEX_FOREGROUND < colors.size) {
                colors[TextStyle.COLOR_INDEX_FOREGROUND] = TERMINAL_FG_ARGB
            }
            if (TextStyle.COLOR_INDEX_BACKGROUND < colors.size) {
                colors[TextStyle.COLOR_INDEX_BACKGROUND] = TERMINAL_BG_ARGB
            }
            if (TextStyle.COLOR_INDEX_CURSOR < colors.size) {
                colors[TextStyle.COLOR_INDEX_CURSOR] = TERMINAL_CURSOR_ARGB
            }
        }
    }
}
