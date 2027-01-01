package com.waku.mobile

import android.app.Application
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.click
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.test.swipe
import com.waku.mobile.data.QuickActionMacro
import com.waku.mobile.terminal.ComposerQuickActionsBar
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = Application::class, qualifiers = "w360dp-h800dp")
class TerminalKeysTest {
    @get:Rule val compose = createComposeRule()

    @OptIn(ExperimentalTestApi::class)
    @Test
    fun tapSwipeAndKeyboardActivateExactlyOneActionAndScrollingSendsNothing() {
        val writes = mutableListOf<String>()
        compose.setContent {
            ComposerQuickActionsBar(
                enabled = true,
                cursorAppMode = false,
                customMacros = listOf(QuickActionMacro(label = "Continue", payload = "continue")),
                onSendRaw = { writes.add(it.decodeToString()) },
                onRunMacro = {},
                onToggleSlashPalette = {},
            )
        }
        val tab = compose.onNodeWithText("⇧Tab")
        tab.performTouchInput { click() }
        tab.performTouchInput { swipe(center, center - Offset(0f, height * 2f)) }
        tab.performSemanticsAction(SemanticsActions.RequestFocus)
        tab.performKeyInput {
            pressKey(Key.Enter)
            keyDown(Key.ShiftLeft)
            pressKey(Key.Enter)
            keyUp(Key.ShiftLeft)
        }
        compose.onNodeWithText("y↵").performTouchInput {
            swipe(center, center - Offset(width * 1.5f, 0f))
        }
        compose.runOnIdle { assertEquals(listOf("\u001b[Z", "\t", "\u001b[Z", "\t"), writes) }
    }
}
