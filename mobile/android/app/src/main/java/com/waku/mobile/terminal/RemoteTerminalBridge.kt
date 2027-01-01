package com.waku.mobile.terminal

import android.util.Log
import com.termux.terminal.TerminalEmulator
import com.termux.terminal.TerminalOutput
import com.termux.terminal.TerminalSession
import com.termux.terminal.TerminalSessionClient
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Bridges remote PTY snapshot/stream byte chunks from `waku-mobile-core` into a Termux
 * [TerminalEmulator] without spawning any local Android subprocess.
 *
 * All mutations to [emulator] are serialized under [lock] so background Rust callbacks
 * and Android UI draws/reads never race.
 */
class RemoteTerminalBridge(
    initialCols: Int = DEFAULT_COLS,
    initialRows: Int = DEFAULT_ROWS,
    private val onEmulatorReplyBytes: (ByteArray) -> Unit = {},
    private val onCopyToClipboard: (String) -> Unit = {},
    private val onScreenMutated: () -> Unit = {},
) {
    private val lock = Any()

    private val _cols = MutableStateFlow(initialCols.coerceAtLeast(MIN_COLS))
    val cols: StateFlow<Int> = _cols.asStateFlow()

    private val _rows = MutableStateFlow(initialRows.coerceAtLeast(MIN_ROWS))
    val rows: StateFlow<Int> = _rows.asStateFlow()

    private val _transcriptText = MutableStateFlow("")
    val transcriptText: StateFlow<String> = _transcriptText.asStateFlow()

    private val _cursorKeysAppMode = MutableStateFlow(false)
    val cursorKeysAppMode: StateFlow<Boolean> = _cursorKeysAppMode.asStateFlow()

    private val _keypadAppMode = MutableStateFlow(false)
    val keypadAppMode: StateFlow<Boolean> = _keypadAppMode.asStateFlow()

    private val _revision = MutableStateFlow(0L)
    val revision: StateFlow<Long> = _revision.asStateFlow()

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

    @Volatile
    private var _emulator: TerminalEmulator = createEmulator(
        initialCols.coerceAtLeast(MIN_COLS),
        initialRows.coerceAtLeast(MIN_ROWS),
    )

    val emulator: TerminalEmulator
        get() = _emulator

    private fun createEmulator(cols: Int, rows: Int): TerminalEmulator {
        return TerminalEmulator(
            terminalOutput,
            cols,
            rows,
            TRANSCRIPT_ROWS,
            sessionClient,
        )
    }

    /**
     * Apply a snapshot from `onTerminalSnapshot` / `attachTerminal`.
     * When [reset] is `true`, resets/rebuilds the emulator at [cols] x [rows] before feeding [data].
     */
    fun applySnapshot(
        reset: Boolean,
        cols: Int,
        rows: Int,
        data: ByteArray,
    ) {
        val safeCols = cols.coerceIn(MIN_COLS, MAX_COLS)
        val safeRows = rows.coerceIn(MIN_ROWS, MAX_ROWS)
        synchronized(lock) {
            if (reset) {
                _emulator = createEmulator(safeCols, safeRows)
            } else if (_emulator.mColumns != safeCols || _emulator.mRows != safeRows) {
                _emulator.resize(safeCols, safeRows)
            }
            if (data.isNotEmpty()) {
                _emulator.append(data, data.size)
            }
            syncDerivedStateLocked()
        }
        onScreenMutated()
    }

    /**
     * Append live output bytes delivered by `onTerminalOutput`.
     */
    fun appendOutput(data: ByteArray) {
        if (data.isEmpty()) return
        synchronized(lock) {
            _emulator.append(data, data.size)
            syncDerivedStateLocked()
        }
        onScreenMutated()
    }

    /**
     * Resize the local emulator viewport (e.g., on `onTerminalResized` or Mobile Fit).
     */
    fun resize(cols: Int, rows: Int) {
        val safeCols = cols.coerceIn(MIN_COLS, MAX_COLS)
        val safeRows = rows.coerceIn(MIN_ROWS, MAX_ROWS)
        synchronized(lock) {
            if (_emulator.mColumns != safeCols || _emulator.mRows != safeRows) {
                _emulator.resize(safeCols, safeRows)
                syncDerivedStateLocked()
            }
        }
        onScreenMutated()
    }

    /**
     * Reset to a clean blank screen (when switching to a different CLI session).
     */
    fun clear(cols: Int = DEFAULT_COLS, rows: Int = DEFAULT_ROWS) {
        val safeCols = cols.coerceIn(MIN_COLS, MAX_COLS)
        val safeRows = rows.coerceIn(MIN_ROWS, MAX_ROWS)
        synchronized(lock) {
            _emulator = createEmulator(safeCols, safeRows)
            syncDerivedStateLocked()
        }
        onScreenMutated()
    }

    /**
     * Extract clean selectable plain text for **Text Reader mode**.
     */
    fun extractPlainText(): String {
        synchronized(lock) {
            return extractPlainTextLocked()
        }
    }

    private fun extractPlainTextLocked(): String {
        val screen = _emulator.screen ?: return ""
        val joined = runCatching { screen.transcriptTextWithFullLinesJoined }.getOrNull()
        val raw = if (!joined.isNullOrEmpty()) {
            joined
        } else {
            runCatching { screen.transcriptText }.getOrDefault("")
        }
        return raw.trimEnd()
    }

    private fun syncDerivedStateLocked() {
        _cols.value = _emulator.mColumns
        _rows.value = _emulator.mRows
        _cursorKeysAppMode.value = _emulator.isCursorKeysApplicationMode
        _keypadAppMode.value = _emulator.isKeypadApplicationMode
        _transcriptText.value = extractPlainTextLocked()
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
