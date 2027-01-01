package com.waku.mobile.terminal

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.waku.mobile.data.QuickActionMacro
import java.nio.charset.StandardCharsets

private data class BuiltinQuickPill(
    val label: String,
    val bytes: ByteArray,
    val isDestructive: Boolean = false,
)

private fun arrowUpBytes(cursorAppMode: Boolean): ByteArray =
    (if (cursorAppMode) "\u001BOA" else "\u001B[A").toByteArray(StandardCharsets.UTF_8)

private fun arrowDownBytes(cursorAppMode: Boolean): ByteArray =
    (if (cursorAppMode) "\u001BOB" else "\u001B[B").toByteArray(StandardCharsets.UTF_8)

private fun arrowRightBytes(cursorAppMode: Boolean): ByteArray =
    (if (cursorAppMode) "\u001BOC" else "\u001B[C").toByteArray(StandardCharsets.UTF_8)

private fun arrowLeftBytes(cursorAppMode: Boolean): ByteArray =
    (if (cursorAppMode) "\u001BOD" else "\u001B[D").toByteArray(StandardCharsets.UTF_8)

/**
 * Compact quick-action pill strip displayed directly above the native Chat Composer:
 * Enter, y, n, Esc, Ctrl+C, Up, Down, Tab, plus user-configured custom macros.
 */
@Composable
fun ComposerQuickActionsBar(
    enabled: Boolean,
    cursorAppMode: Boolean,
    customMacros: List<QuickActionMacro>,
    onSendRaw: (ByteArray) -> Unit,
    onRunMacro: (QuickActionMacro) -> Unit,
    modifier: Modifier = Modifier,
) {
    val builtins = listOf(
        BuiltinQuickPill("Enter", byteArrayOf('\r'.code.toByte())),
        BuiltinQuickPill("y", "y\r".toByteArray(StandardCharsets.UTF_8)),
        BuiltinQuickPill("n", "n\r".toByteArray(StandardCharsets.UTF_8)),
        BuiltinQuickPill("Esc", byteArrayOf(0x1B)),
        BuiltinQuickPill("Ctrl+C", byteArrayOf(0x03), isDestructive = true),
        BuiltinQuickPill("↑", arrowUpBytes(cursorAppMode)),
        BuiltinQuickPill("↓", arrowDownBytes(cursorAppMode)),
        BuiltinQuickPill("Tab", byteArrayOf('\t'.code.toByte())),
    )

    Row(
        modifier = modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 8.dp, vertical = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        builtins.forEach { pill ->
            KeyPill(
                label = pill.label,
                enabled = enabled,
                active = false,
                destructive = pill.isDestructive,
                onClick = { onSendRaw(pill.bytes) },
            )
        }
        customMacros.forEach { macro ->
            KeyPill(
                label = macro.label,
                enabled = enabled,
                active = false,
                destructive = false,
                accent = true,
                onClick = { onRunMacro(macro) },
            )
        }
    }
}

/**
 * Fixed Extra Keys bar shown above the soft keyboard in Direct PTY Keyboard mode:
 * Esc, Tab, Shift+Tab, Ctrl (latch), Alt (latch), arrows, Ctrl+C, Paste.
 */
@Composable
fun DirectPtyExtraKeysBar(
    enabled: Boolean,
    ctrlLatched: Boolean,
    altLatched: Boolean,
    cursorAppMode: Boolean,
    onToggleCtrl: () -> Unit,
    onToggleAlt: () -> Unit,
    onSendRaw: (ByteArray) -> Unit,
    onPasteClipboard: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 8.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        KeyPill(
            label = "Esc",
            enabled = enabled,
            onClick = { onSendRaw(byteArrayOf(0x1B)) },
        )
        KeyPill(
            label = "Tab",
            enabled = enabled,
            onClick = { onSendRaw(byteArrayOf('\t'.code.toByte())) },
        )
        KeyPill(
            label = "Shift+Tab",
            enabled = enabled,
            onClick = { onSendRaw("\u001B[Z".toByteArray(StandardCharsets.UTF_8)) },
        )
        KeyPill(
            label = "Ctrl",
            enabled = enabled,
            active = ctrlLatched,
            onClick = onToggleCtrl,
        )
        KeyPill(
            label = "Alt",
            enabled = enabled,
            active = altLatched,
            onClick = onToggleAlt,
        )
        KeyPill(
            label = "↑",
            enabled = enabled,
            onClick = { onSendRaw(arrowUpBytes(cursorAppMode)) },
        )
        KeyPill(
            label = "↓",
            enabled = enabled,
            onClick = { onSendRaw(arrowDownBytes(cursorAppMode)) },
        )
        KeyPill(
            label = "←",
            enabled = enabled,
            onClick = { onSendRaw(arrowLeftBytes(cursorAppMode)) },
        )
        KeyPill(
            label = "→",
            enabled = enabled,
            onClick = { onSendRaw(arrowRightBytes(cursorAppMode)) },
        )
        KeyPill(
            label = "Ctrl+C",
            enabled = enabled,
            destructive = true,
            onClick = { onSendRaw(byteArrayOf(0x03)) },
        )
        KeyPill(
            label = "Paste",
            enabled = enabled,
            accent = true,
            onClick = onPasteClipboard,
        )
    }
}

@Composable
private fun KeyPill(
    label: String,
    enabled: Boolean,
    active: Boolean = false,
    destructive: Boolean = false,
    accent: Boolean = false,
    onClick: () -> Unit,
) {
    val containerColor = when {
        !enabled -> MaterialTheme.colorScheme.surfaceContainerLow
        active -> MaterialTheme.colorScheme.primary
        destructive -> MaterialTheme.colorScheme.errorContainer
        accent -> MaterialTheme.colorScheme.secondaryContainer
        else -> MaterialTheme.colorScheme.surfaceContainerHigh
    }
    val contentColor = when {
        !enabled -> MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.45f)
        active -> MaterialTheme.colorScheme.onPrimary
        destructive -> MaterialTheme.colorScheme.onErrorContainer
        accent -> MaterialTheme.colorScheme.onSecondaryContainer
        else -> MaterialTheme.colorScheme.onSurface
    }
    val borderColor = when {
        active -> MaterialTheme.colorScheme.primary
        destructive -> MaterialTheme.colorScheme.error.copy(alpha = 0.45f)
        else -> MaterialTheme.colorScheme.outlineVariant
    }

    Surface(
        onClick = onClick,
        enabled = enabled,
        shape = RoundedCornerShape(8.dp),
        color = containerColor,
        contentColor = contentColor,
        border = BorderStroke(1.dp, borderColor),
        modifier = Modifier.height(34.dp),
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 11.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = label,
                style = MaterialTheme.typography.labelMedium.copy(
                    fontFamily = FontFamily.Monospace,
                    fontWeight = if (active) FontWeight.Bold else FontWeight.Medium,
                ),
            )
        }
    }
}
