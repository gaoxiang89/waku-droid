package com.waku.mobile

import android.app.Activity
import android.app.Application
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.inputmethod.EditorInfo
import androidx.test.core.app.ApplicationProvider
import com.waku.mobile.data.ActiveTerminalState
import com.waku.mobile.data.TerminalDisplayMode
import com.waku.mobile.terminal.DirectPtyInputSinkView
import com.waku.mobile.terminal.RemoteTerminalBridge
import com.waku.mobile.terminal.RemoteTerminalCanvas
import com.waku.mobile.ui.extractLastBlock
import com.waku.mobile.ui.formatCompactPath
import com.waku.mobile.ui.formatShellOrProcessTitle
import com.waku.mobile.ui.imageSampleSize
import java.time.Duration
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class)
class TerminalTest {
    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun firstFrameAndHardwareKeysNeedNoLocalSession() {
        val bridge = RemoteTerminalBridge()
        val view = RemoteTerminalCanvas(ApplicationProvider.getApplicationContext())
        view.layout(0, 0, 720, 1200)
        bridge.applySnapshot(true, 40, 12, "Narel".toByteArray())
        view.update(bridge.emulator, bridge.revision.value, 14, false)
        val frame = Bitmap.createBitmap(720, 1200, Bitmap.Config.ARGB_8888)
        view.draw(Canvas(frame))
        assertTrue((0 until 160).any { x -> (0 until 100).any { y -> frame.getPixel(x, y) != 0 } })
        assertFalse(view.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_A)))
        assertFalse(view.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_UP)))
        assertEquals("Narel", bridge.emulator.screen.transcriptText)
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun shortViewportShowsPromptAndFollowsCursorToLastRow() {
        val bridge = RemoteTerminalBridge()
        val view = RemoteTerminalCanvas(ApplicationProvider.getApplicationContext())
        view.layout(0, 0, 320, 100)
        bridge.applySnapshot(true, 80, 40, "\u001b[?25lprompt".toByteArray())
        fun hasText(): Boolean {
            view.update(bridge.emulator, bridge.revision.value, 14, false)
            val frame = Bitmap.createBitmap(320, 100, Bitmap.Config.ARGB_8888)
            view.draw(Canvas(frame))
            return (0 until 160).any { x -> (0 until 100).any { y -> Color.green(frame.getPixel(x, y)) > 80 } }
        }
        assertTrue("initial prompt is visible", hasText())
        bridge.appendOutput("\u001b[40;1Hlast row".toByteArray())
        assertTrue("last row is visible", hasText())
    }

    @Test
    fun outputMovesSelectionAndScrolledViewWithTheirText() {
        val bridge = RemoteTerminalBridge()
        // An activity is needed for the floating copy toolbar.
        val activity = Robolectric.buildActivity(Activity::class.java).setup().get()
        val view = RemoteTerminalCanvas(activity)
        activity.setContentView(view)
        fun update() = view.update(bridge.emulator, bridge.revision.value, 14, false)
        fun output(range: IntRange) {
            bridge.appendOutput(range.joinToString("") { "\r\nline$it" }.toByteArray())
            update()
        }
        fun touch(action: Int) {
            val now = SystemClock.uptimeMillis()
            MotionEvent.obtain(now, now, action, 0f, 1f, 0).let { view.onTouchEvent(it); it.recycle() }
        }
        fun selectTopLeftCell() {
            touch(MotionEvent.ACTION_DOWN)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(2))
            touch(MotionEvent.ACTION_UP)
        }

        view.layout(0, 0, 720, 1200)
        bridge.applySnapshot(true, 40, 6, "line0".toByteArray())
        update()
        output(1..20)
        assertEquals("line15", view.topLine())

        // At the bottom the view follows output.
        output(21..21)
        assertEquals("line16", view.topLine())

        val coordinates = MotionEvent.PointerCoords().apply { setAxisValue(MotionEvent.AXIS_VSCROLL, 2f) }
        val pointer = MotionEvent.PointerProperties()
        val wheel = MotionEvent.obtain(
            0, 0, MotionEvent.ACTION_SCROLL, 1, arrayOf(pointer), arrayOf(coordinates),
            0, 0, 1f, 1f, 0, 0, InputDevice.SOURCE_MOUSE, 0,
        )
        view.onGenericMotionEvent(wheel)
        assertEquals("line10", view.topLine())
        output(22..30)
        assertEquals("line10", view.topLine())

        selectTopLeftCell()
        assertEquals("l", view.selectedText())
        bridge.appendOutput("\r\nX".toByteArray())
        update()
        output(31..40)
        assertEquals("line10", view.topLine())
        assertEquals("l", view.selectedText())

        // A reflow or another screen leaves nothing to keep the selection on.
        bridge.appendOutput("\u001b[?1049h".toByteArray())
        update()
        assertEquals(null, view.selectedText())
    }

    @Test
    fun directInputHonorsModeModifiersAndDisabledState() {
        val sink = DirectPtyInputSinkView(ApplicationProvider.getApplicationContext())
        val writes = mutableListOf<String>()
        sink.onRawBytes = { writes.add(it.decodeToString()) }
        sink.inputEnabled = true
        val ime = sink.onCreateInputConnection(EditorInfo())
        ime.commitText("你好\n", 1)
        sink.readCtrl = { true }
        ime.commitText("c", 1)
        sink.readCtrl = { false }
        sink.isCursorKeysAppMode = { true }
        assertTrue(sink.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_UP)))
        sink.inputEnabled = false
        ime.commitText("late", 1)
        assertFalse(sink.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_A)))
        assertEquals(listOf("你好\r", "\u0003", "\u001bOA"), writes)
    }

    @Test
    fun readerConflatesBurstsAndKeepsFinalOutput() = runTest {
        val bridge = RemoteTerminalBridge()
        val texts = mutableListOf<String>()
        bridge.applySnapshot(true, 80, 24, "first".toByteArray())
        val reader = launch { bridge.transcriptText.take(2).toList(texts) }
        testScheduler.runCurrent()
        bridge.appendOutput(" live".toByteArray())
        bridge.applySnapshot(false, 80, 24, " resumed".toByteArray())
        bridge.appendOutput(".".toByteArray())
        assertEquals(listOf("first"), texts)
        reader.join()
        assertEquals(listOf("first", "first live resumed."), texts)
        bridge.clear()
        assertEquals("", bridge.emulator.screen.transcriptText)
    }

    @Test
    fun outputMustMatchTheEntireAttachedStream() {
        val active = ActiveTerminalState("local", "session", "runtime")
        assertTrue(active.matches("local", "session", "runtime"))
        assertFalse(active.matches("local", "session", "old-runtime"))
        assertFalse(active.matches("local", "other", "runtime"))
        assertFalse(active.matches("other", "session", "runtime"))
    }

    @Test
    fun fitPreservesTheOriginalGridAcrossRepeatedMeasurements() {
        val active = ActiveTerminalState("local", "session", "runtime", cols = 132, rows = 38)
        val fit = active.withDisplayMode(TerminalDisplayMode.MOBILE_FIT)
            .copy(cols = 40, rows = 18).withDisplayMode(TerminalDisplayMode.MOBILE_FIT)
        assertEquals(132 to 38, fit.beforeFit)
        assertEquals(null, fit.withDisplayMode(TerminalDisplayMode.FOLLOW_DESKTOP).beforeFit)
    }

    @Test
    fun largeImagesAreSubsampledBeforePixelAllocation() {
        assertEquals(1, imageSampleSize(2048, 1200))
        assertEquals(2, imageSampleSize(2049, 1080))
        assertEquals(8, imageSampleSize(8000, 12000))
    }

    @Test
    fun kittyKeyboardProtocolSequencesAreSanitizedAcrossChunks() {
        val bridge = RemoteTerminalBridge()
        bridge.applySnapshot(true, 60, 12, "\u001b[=5;1uAntigravity".toByteArray())
        // Also test a split CSI sequence across two chunks and standard DEC sequence preservation
        bridge.appendOutput(" \u001b[>1".toByteArray())
        bridge.appendOutput(";2u\u001b[?25lCLI".toByteArray())
        assertEquals("Antigravity CLI", bridge.emulator.screen.transcriptText)
    }

    @Test
    fun rawWindowsPathsAndSessionTitlesAreFormattedCleanly() {
        assertEquals(
            "PowerShell 7",
            formatShellOrProcessTitle("C:\\Program Files\\PowerShell\\7\\pwsh.exe"),
        )
        assertEquals(
            "CMD",
            formatShellOrProcessTitle("C:\\Windows\\System32\\cmd.exe"),
        )
        assertEquals(
            "Antigravity CLI",
            formatShellOrProcessTitle("Antigravity CLI"),
        )
        assertEquals(
            "~/git/waku-droid",
            formatCompactPath("C:\\Users\\gaoxi\\git\\waku-droid"),
        )
        assertEquals(
            "> ls\nCargo.toml",
            extractLastBlock("> echo hi\nhi\n> ls\nCargo.toml\n\n"),
        )
    }
}
