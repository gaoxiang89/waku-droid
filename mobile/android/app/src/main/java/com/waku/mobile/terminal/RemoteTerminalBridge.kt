package com.waku.mobile.terminal

import android.util.Log
import androidx.annotation.MainThread
import com.termux.terminal.TerminalEmulator
import com.termux.terminal.TerminalOutput
import com.termux.terminal.TerminalSession
import com.termux.terminal.TerminalSessionClient
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.flow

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
    private val onEmulatorReplyBytes: (ByteArray) -> Unit = {},
    private val onCopyToClipboard: (String) -> Unit = {},
) {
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

    private val terminalOutput = object : TerminalOutput() {
        override fun write(data: ByteArray, offset: Int, count: Int) {
            if (count <= 0) return
            val slice = data.copyOfRange(offset, (offset + count).coerceAtMost(data.size))
            onEmulatorReplyBytes(slice)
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
        return TerminalEmulator(
            terminalOutput,
            cols,
            rows,
            TRANSCRIPT_ROWS,
            sessionClient,
        )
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
            emulator = createEmulator(safeCols, safeRows)
        } else if (emulator.mColumns != safeCols || emulator.mRows != safeRows) {
            emulator.resize(safeCols, safeRows)
        }
        if (data.isNotEmpty()) emulator.append(data, data.size)
        syncDerivedState()
    }

    @MainThread
    fun appendOutput(data: ByteArray) {
        if (data.isEmpty()) return
        emulator.append(data, data.size)
        syncDerivedState()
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
    }
}
