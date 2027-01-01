package com.waku.mobile.terminal

import androidx.compose.animation.animateColorAsState
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.ChatBubbleOutline
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material.icons.rounded.OpenWith
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.isShiftPressed
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.waku.mobile.data.QuickActionMacro
import com.waku.mobile.ui.theme.WakuMonoFontFamily
import com.waku.mobile.ui.theme.WakuStatusColors
import java.nio.charset.StandardCharsets
import kotlin.math.abs

internal fun arrowUpBytes(cursorAppMode: Boolean): ByteArray =
    (if (cursorAppMode) "\u001BOA" else "\u001B[A").toByteArray(StandardCharsets.UTF_8)

internal fun arrowDownBytes(cursorAppMode: Boolean): ByteArray =
    (if (cursorAppMode) "\u001BOB" else "\u001B[B").toByteArray(StandardCharsets.UTF_8)

internal fun arrowRightBytes(cursorAppMode: Boolean): ByteArray =
    (if (cursorAppMode) "\u001BOC" else "\u001B[C").toByteArray(StandardCharsets.UTF_8)

internal fun arrowLeftBytes(cursorAppMode: Boolean): ByteArray =
    (if (cursorAppMode) "\u001BOD" else "\u001B[D").toByteArray(StandardCharsets.UTF_8)

/**
 * Compact borderless quick-action strip shown above the unified Chat Composer.
 * Keeps slash, confirmation, navigation, interrupt, and raw Enter within thumb reach.
 */
@Composable
fun ComposerQuickActionsBar(
    enabled: Boolean,
    cursorAppMode: Boolean,
    customMacros: List<QuickActionMacro>,
    onSendRaw: (ByteArray) -> Unit,
    onRunMacro: (QuickActionMacro) -> Unit,
    onToggleSlashPalette: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scrollState = rememberScrollState()
    Row(
        modifier = modifier
            .fillMaxWidth()
            .background(WakuStatusColors.TerminalChrome)
            .horizontalScrollFade(scrollState, WakuStatusColors.TerminalChrome)
            .horizontalScroll(scrollState)
            .padding(horizontal = 8.dp, vertical = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        TonalKeyCap(
            label = "/",
            enabled = enabled,
            tone = KeyTone.ACCENT,
            onTap = onToggleSlashPalette,
        )
        TonalKeyCap(
            label = "y↵",
            secondaryHint = "yes↵",
            enabled = enabled,
            tone = KeyTone.POSITIVE,
            onTap = { onSendRaw("y\r".toByteArray(StandardCharsets.UTF_8)) },
            onSwipeUp = { onSendRaw("yes\r".toByteArray(StandardCharsets.UTF_8)) },
        )
        TonalKeyCap(
            label = "n↵",
            enabled = enabled,
            onTap = { onSendRaw("n\r".toByteArray(StandardCharsets.UTF_8)) },
        )
        TonalKeyCap(
            label = "⇧Tab",
            secondaryHint = "Tab",
            enabled = enabled,
            onTap = { onSendRaw("\u001B[Z".toByteArray(StandardCharsets.UTF_8)) },
            onSwipeUp = { onSendRaw(byteArrayOf('\t'.code.toByte())) },
        )
        TonalKeyCap(
            label = "Esc",
            enabled = enabled,
            onTap = { onSendRaw(byteArrayOf(0x1B)) },
        )
        ThumbDpadCap(
            enabled = enabled,
            cursorAppMode = cursorAppMode,
            onSendRaw = onSendRaw,
        )
        TonalKeyCap(
            label = "^C",
            enabled = enabled,
            tone = KeyTone.DESTRUCTIVE,
            onTap = { onSendRaw(byteArrayOf(0x03)) },
        )
        TonalKeyCap(
            label = "↵",
            enabled = enabled,
            tone = KeyTone.ACCENT,
            onTap = { onSendRaw(byteArrayOf('\r'.code.toByte())) },
        )
        customMacros.forEach { macro ->
            TonalKeyCap(
                label = macro.label,
                enabled = enabled,
                tone = KeyTone.SUBTLE_ACCENT,
                onTap = { onRunMacro(macro) },
            )
        }
    }
}

/**
 * Single-row, edge-to-edge Direct PTY accessory dock.
 * Replaces the old 2-row keybar + "Direct PTY mode" footer with swipe-up secondary keys,
 * a thumb swipe D-pad, and an integrated Chat Composer switch button.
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
    onSwitchToComposer: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .background(WakuStatusColors.TerminalChrome)
            .padding(horizontal = 8.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(5.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        val scrollState = rememberScrollState()
        Row(
            modifier = Modifier
                .weight(1f)
                .horizontalScrollFade(scrollState, WakuStatusColors.TerminalChrome)
                .horizontalScroll(scrollState),
            horizontalArrangement = Arrangement.spacedBy(5.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            TonalKeyCap(
                label = "Esc",
                enabled = enabled,
                onTap = { onSendRaw(byteArrayOf(0x1B)) },
            )
            TonalKeyCap(
                label = "Tab",
                secondaryHint = "⇧Tab",
                enabled = enabled,
                onTap = { onSendRaw(byteArrayOf('\t'.code.toByte())) },
                onSwipeUp = { onSendRaw("\u001B[Z".toByteArray(StandardCharsets.UTF_8)) },
            )
            TonalKeyCap(
                label = "Ctrl",
                secondaryHint = "^D",
                enabled = enabled,
                active = ctrlLatched,
                onTap = onToggleCtrl,
                onSwipeUp = { onSendRaw(byteArrayOf(0x04)) },
            )
            TonalKeyCap(
                label = "Alt",
                secondaryHint = "^L",
                enabled = enabled,
                active = altLatched,
                onTap = onToggleAlt,
                onSwipeUp = { onSendRaw(byteArrayOf(0x0C)) },
            )
            ThumbDpadCap(
                enabled = enabled,
                cursorAppMode = cursorAppMode,
                onSendRaw = onSendRaw,
            )
            TonalKeyCap(
                label = "^C",
                enabled = enabled,
                tone = KeyTone.DESTRUCTIVE,
                onTap = { onSendRaw(byteArrayOf(0x03)) },
            )
            TonalIconKeyCap(
                icon = Icons.Rounded.ContentPaste,
                contentDescription = "粘贴",
                enabled = enabled,
                onTap = onPasteClipboard,
            )
            TonalKeyCap(
                label = "↵",
                enabled = enabled,
                tone = KeyTone.ACCENT,
                onTap = { onSendRaw(byteArrayOf('\r'.code.toByte())) },
            )
        }

        // Pinned 1-tap switch back to Chat Composer (no separate footer row needed)
        TonalIconKeyCap(
            icon = Icons.Outlined.ChatBubbleOutline,
            contentDescription = "切换到消息输入框",
            enabled = true,
            tone = KeyTone.ACCENT,
            onTap = onSwitchToComposer,
        )
    }
}

private enum class KeyTone {
    DEFAULT,
    ACCENT,
    SUBTLE_ACCENT,
    POSITIVE,
    DESTRUCTIVE,
}

@Composable
private fun TonalKeyCap(
    label: String,
    enabled: Boolean,
    secondaryHint: String? = null,
    active: Boolean = false,
    tone: KeyTone = KeyTone.DEFAULT,
    onTap: () -> Unit,
    onSwipeUp: (() -> Unit)? = null,
) {
    val haptic = LocalHapticFeedback.current
    val density = LocalDensity.current
    val swipeThresholdPx = with(density) { 22.dp.toPx() }
    var swipeTriggered by remember { mutableStateOf(false) }
    val latestSwipe by rememberUpdatedState(onSwipeUp)
    val interactions = remember { MutableInteractionSource() }
    val isPressed by interactions.collectIsPressedAsState()
    val focused by interactions.collectIsFocusedAsState()

    val targetContainer = when {
        !enabled -> WakuStatusColors.TerminalChromeElevated.copy(alpha = 0.45f)
        active -> MaterialTheme.colorScheme.primary
        swipeTriggered -> MaterialTheme.colorScheme.primary.copy(alpha = 0.85f)
        isPressed -> WakuStatusColors.TerminalKeyPressed
        tone == KeyTone.ACCENT -> Color(0xFF1E2D4A)
        tone == KeyTone.SUBTLE_ACCENT -> Color(0xFF1A2538)
        tone == KeyTone.POSITIVE -> Color(0xFF16322B)
        tone == KeyTone.DESTRUCTIVE -> Color(0xFF3A1B24)
        else -> WakuStatusColors.TerminalKeySurface
    }
    val containerColor by animateColorAsState(targetContainer, label = "keyBg")

    val contentColor = when {
        !enabled -> WakuStatusColors.TerminalMuted.copy(alpha = 0.35f)
        active || swipeTriggered -> MaterialTheme.colorScheme.onPrimary
        tone == KeyTone.ACCENT -> Color(0xFF93B8FF)
        tone == KeyTone.SUBTLE_ACCENT -> Color(0xFFA8C5FA)
        tone == KeyTone.POSITIVE -> WakuStatusColors.Online
        tone == KeyTone.DESTRUCTIVE -> WakuStatusColors.Error
        else -> WakuStatusColors.TerminalForeground
    }

    Column(
        modifier = Modifier
            .heightIn(min = 42.dp)
            .widthIn(min = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(containerColor)
            .then(if (focused) Modifier.border(2.dp, contentColor, RoundedCornerShape(8.dp)) else Modifier)
            .then(
                if (enabled && onSwipeUp != null) {
                    Modifier.semantics {
                        customActions = listOf(CustomAccessibilityAction("上滑发送 $secondaryHint") {
                            onSwipeUp()
                            true
                        })
                    }.onPreviewKeyEvent {
                        if (it.key != Key.Enter || !it.isShiftPressed) return@onPreviewKeyEvent false
                        if (it.type == KeyEventType.KeyUp) onSwipeUp()
                        true
                    }.pointerInput(swipeThresholdPx) {
                        var totalDy = 0f
                        detectVerticalDragGestures(
                            onDragStart = {
                                totalDy = 0f
                                swipeTriggered = false
                            },
                            onDragEnd = {
                                if (swipeTriggered) {
                                    haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                    latestSwipe?.invoke()
                                }
                                swipeTriggered = false
                            },
                            onDragCancel = { swipeTriggered = false },
                            onVerticalDrag = { change, dragAmount ->
                                change.consume()
                                totalDy += dragAmount
                                swipeTriggered = totalDy <= -swipeThresholdPx
                            },
                        )
                    }
                } else {
                    Modifier
                },
            )
            .clickable(
                interactionSource = interactions,
                indication = null,
                enabled = enabled,
                role = Role.Button,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                onTap()
            }
            .padding(horizontal = 7.dp, vertical = 2.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        if (secondaryHint != null && !active) {
            Text(
                text = "↑$secondaryHint",
                color = contentColor.copy(alpha = 0.78f),
                fontFamily = WakuMonoFontFamily,
                fontSize = 9.sp,
                lineHeight = 11.sp,
                maxLines = 1,
            )
        }
        Text(
            text = label,
            color = contentColor,
            fontFamily = WakuMonoFontFamily,
            fontSize = 13.sp,
            lineHeight = 16.sp,
            fontWeight = if (active) FontWeight.Bold else FontWeight.Medium,
            maxLines = 1,
        )
    }
}

@Composable
private fun TonalIconKeyCap(
    icon: ImageVector,
    contentDescription: String,
    enabled: Boolean,
    tone: KeyTone = KeyTone.DEFAULT,
    onTap: () -> Unit,
) {
    val haptic = LocalHapticFeedback.current
    val containerColor = when {
        !enabled -> WakuStatusColors.TerminalChromeElevated.copy(alpha = 0.45f)
        tone == KeyTone.ACCENT -> Color(0xFF1E2D4A)
        else -> WakuStatusColors.TerminalKeySurface
    }
    val tint = when {
        !enabled -> WakuStatusColors.TerminalMuted.copy(alpha = 0.35f)
        tone == KeyTone.ACCENT -> Color(0xFF93B8FF)
        else -> WakuStatusColors.TerminalForeground
    }
    Surface(
        onClick = {
            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
            onTap()
        },
        enabled = enabled,
        shape = RoundedCornerShape(8.dp),
        color = containerColor,
        modifier = Modifier.size(width = 44.dp, height = 42.dp),
    ) {
        Box(contentAlignment = Alignment.Center) {
            Icon(
                imageVector = icon,
                contentDescription = contentDescription,
                tint = tint,
                modifier = Modifier.size(17.dp),
            )
        }
    }
}

/**
 * Compact 4-way thumb trackpad / D-pad key:
 * - Tap sends Up arrow (quick command history recall)
 * - Drag in any direction steps ↑ ↓ ← → continuously with haptic ticks
 */
@Composable
private fun ThumbDpadCap(
    enabled: Boolean,
    cursorAppMode: Boolean,
    onSendRaw: (ByteArray) -> Unit,
) {
    val haptic = LocalHapticFeedback.current
    val density = LocalDensity.current
    val stepPx = with(density) { 18.dp.toPx() }
    var activeDir by remember { mutableStateOf<String?>(null) }
    val interactions = remember { MutableInteractionSource() }
    val focused by interactions.collectIsFocusedAsState()
    val send by rememberUpdatedState(onSendRaw)

    val bg by animateColorAsState(
        targetValue = when {
            !enabled -> WakuStatusColors.TerminalChromeElevated.copy(alpha = 0.45f)
            activeDir != null -> MaterialTheme.colorScheme.primary
            else -> WakuStatusColors.TerminalKeySurface
        },
        label = "dpadBg",
    )
    val fg = when {
        !enabled -> WakuStatusColors.TerminalMuted.copy(alpha = 0.35f)
        activeDir != null -> MaterialTheme.colorScheme.onPrimary
        else -> WakuStatusColors.TerminalForeground
    }

    Box(
        modifier = Modifier
            .heightIn(min = 42.dp)
            .widthIn(min = 44.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(bg)
            .then(if (focused) Modifier.border(2.dp, fg, RoundedCornerShape(8.dp)) else Modifier)
            .onPreviewKeyEvent {
                if (!enabled || it.type != KeyEventType.KeyDown) return@onPreviewKeyEvent false
                send(when (it.key) {
                    Key.DirectionUp -> arrowUpBytes(cursorAppMode)
                    Key.DirectionDown -> arrowDownBytes(cursorAppMode)
                    Key.DirectionLeft -> arrowLeftBytes(cursorAppMode)
                    Key.DirectionRight -> arrowRightBytes(cursorAppMode)
                    else -> return@onPreviewKeyEvent false
                })
                true
            }
            .clickable(
                interactionSource = interactions,
                indication = null,
                enabled = enabled,
                role = Role.Button,
            ) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                send(arrowUpBytes(cursorAppMode))
            }
            .pointerInput(enabled, cursorAppMode) {
                if (!enabled) return@pointerInput
                var accX = 0f
                var accY = 0f
                detectDragGestures(
                    onDragStart = {
                        accX = 0f
                        accY = 0f
                    },
                    onDragEnd = { activeDir = null },
                    onDragCancel = { activeDir = null },
                    onDrag = { change, dragAmount ->
                        change.consume()
                        accX += dragAmount.x
                        accY += dragAmount.y
                        if (abs(accX) >= stepPx || abs(accY) >= stepPx) {
                            if (abs(accX) > abs(accY)) {
                                if (accX > 0) {
                                    activeDir = "→"
                                    send(arrowRightBytes(cursorAppMode))
                                } else {
                                    activeDir = "←"
                                    send(arrowLeftBytes(cursorAppMode))
                                }
                                accX = 0f
                                accY = 0f
                            } else {
                                if (accY > 0) {
                                    activeDir = "↓"
                                    send(arrowDownBytes(cursorAppMode))
                                } else {
                                    activeDir = "↑"
                                    send(arrowUpBytes(cursorAppMode))
                                }
                                accX = 0f
                                accY = 0f
                            }
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        }
                    },
                )
            }
            .padding(horizontal = 9.dp),
        contentAlignment = Alignment.Center,
    ) {
        if (activeDir != null) {
            Text(
                text = activeDir!!,
                color = fg,
                fontFamily = WakuMonoFontFamily,
                fontSize = 14.sp,
                fontWeight = FontWeight.Bold,
            )
        } else {
            Icon(
                imageVector = Icons.Rounded.OpenWith,
                contentDescription = "方向键，点按向上，滑动选择方向",
                tint = fg,
                modifier = Modifier.size(16.dp),
            )
        }
    }
}

private fun Modifier.horizontalScrollFade(
    scrollState: ScrollState,
    edgeColor: Color,
    fadeWidthDp: Dp = 20.dp,
): Modifier = drawWithCache {
    val fadePx = fadeWidthDp.toPx().coerceAtMost(size.width / 3f)
    val edgeSize = Size(fadePx, size.height)
    val right = Offset(size.width - fadePx, 0f)
    val leftFade = Brush.horizontalGradient(listOf(edgeColor, Color.Transparent), 0f, fadePx)
    val rightFade = Brush.horizontalGradient(listOf(Color.Transparent, edgeColor), right.x, size.width)
    onDrawWithContent {
        drawContent()
        if (fadePx <= 0f) return@onDrawWithContent
        if (scrollState.canScrollBackward) drawRect(leftFade, Offset.Zero, edgeSize)
        if (scrollState.canScrollForward) drawRect(rightFade, right, edgeSize)
    }
}
