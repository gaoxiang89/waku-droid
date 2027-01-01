package com.waku.mobile.ui.screens

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.pm.PackageManager
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardReturn
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.automirrored.rounded.Subject
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ArrowDownward
import androidx.compose.material.icons.rounded.CameraAlt
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.DesktopWindows
import androidx.compose.material.icons.rounded.Fullscreen
import androidx.compose.material.icons.rounded.FullscreenExit
import androidx.compose.material.icons.rounded.Image
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.MoreVert
import androidx.compose.material.icons.rounded.Remove
import androidx.compose.material.icons.rounded.Smartphone
import androidx.compose.material.icons.rounded.SyncProblem
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.waku.mobile.data.AppPreferences
import com.waku.mobile.data.TerminalDisplayMode
import com.waku.mobile.data.TerminalInputMode
import com.waku.mobile.data.sessionKey
import com.waku.mobile.terminal.ComposerQuickActionsBar
import com.waku.mobile.terminal.DirectPtyExtraKeysBar
import com.waku.mobile.terminal.TerminalCanvasView
import com.waku.mobile.ui.AppViewModel
import com.waku.mobile.ui.extractLastBlock
import com.waku.mobile.ui.resolveSessionDisplayMeta
import com.waku.mobile.ui.theme.WakuMonoFontFamily
import com.waku.mobile.ui.theme.WakuStatusColors
import kotlinx.coroutines.delay
import uniffi.waku_mobile_core.ConnectionState
import uniffi.waku_mobile_core.MobileHostConnectionState
import uniffi.waku_mobile_core.MobileHostSummary
import uniffi.waku_mobile_core.MobilePermissionTier
import uniffi.waku_mobile_core.MobileResizeController
import uniffi.waku_mobile_core.MobileSessionSummary
import java.io.File
import java.nio.charset.StandardCharsets

private data class BuiltinSlashCommand(
    val command: String,
    val description: String,
)

private val BUILTIN_SLASH_COMMANDS = listOf(
    BuiltinSlashCommand("/compact", "压缩上下文"),
    BuiltinSlashCommand("/plan", "规划模式"),
    BuiltinSlashCommand("/clear", "清空对话"),
    BuiltinSlashCommand("/diff", "查看改动"),
    BuiltinSlashCommand("/status", "查看状态"),
    BuiltinSlashCommand("/help", "帮助"),
)

/**
 * Page 2 (Core CLI Conversation View) — Obsidian ultra-compact mobile layout:
 * - Single 48dp top bar with cleaned session title, status dot, swipe-to-switch sibling panes,
 *   tap-to-open Session/Pane Bottom Sheet, compact Display Mode menu, and Zen mode toggle
 * - Edge-to-edge Obsidian terminal canvas with JetBrains Mono, 8dp padding, pinch-zoom HUD,
 *   and floating jump-to-bottom pill
 * - Unified borderless bottom input dock (Chat Composer with slash palette + quick Enter,
 *   or single-row Direct PTY bar with swipe-up keys & thumb swipe D-pad)
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TerminalScreen(
    viewModel: AppViewModel,
    hostId: String,
    sessionId: String,
    runtimeId: String,
    onSwitchSession: (hostId: String, sessionId: String, runtimeId: String) -> Unit,
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    val haptic = LocalHapticFeedback.current
    val connectionState by viewModel.connectionState.collectAsStateWithLifecycle()
    val helloInfo by viewModel.helloInfo.collectAsStateWithLifecycle()
    val activeGateway by viewModel.activeGateway.collectAsStateWithLifecycle()
    val hosts by viewModel.hosts.collectAsStateWithLifecycle()
    val sessions by viewModel.sessions.collectAsStateWithLifecycle()
    val attached by viewModel.activeTerminal.collectAsStateWithLifecycle()
    val activeTerminal = attached?.takeIf { it.matches(hostId, sessionId, runtimeId) }
    val composerDrafts by viewModel.composerDrafts.collectAsStateWithLifecycle()
    val preferences by viewModel.preferences.collectAsStateWithLifecycle()

    val bridge = viewModel.terminalBridge
    val cursorAppMode by bridge.cursorKeysAppMode.collectAsStateWithLifecycle()

    var showMoreMenu by remember { mutableStateOf(false) }
    var showModeMenu by remember { mutableStateOf(false) }
    var showSessionSheet by remember { mutableStateOf(false) }
    var showCloseConfirmDialog by remember { mutableStateOf(false) }
    var zenMode by rememberSaveable { mutableStateOf(false) }
    var ctrlLatched by remember { mutableStateOf(false) }
    var altLatched by remember { mutableStateOf(false) }
    var jumpToBottomToken by remember { mutableIntStateOf(0) }
    var zoomHudVisible by remember { mutableStateOf(false) }
    var zoomHudTick by remember { mutableIntStateOf(0) }

    LaunchedEffect(zoomHudTick) {
        if (zoomHudTick > 0) {
            zoomHudVisible = true
            delay(1100)
            zoomHudVisible = false
        }
    }

    BackHandler {
        if (zenMode) {
            zenMode = false
        } else {
            onBack()
        }
    }

    val isOnline = connectionState is ConnectionState.Online
    val isHostConnected = hosts.any { it.id == hostId && it.state == MobileHostConnectionState.CONNECTED }
    LaunchedEffect(hostId, sessionId, runtimeId, isOnline, isHostConnected) {
        if (!isOnline || activeTerminal != null) return@LaunchedEffect
        viewModel.attachToSession(hostId, sessionId, runtimeId)
    }

    val currentSession = remember(sessions, hostId, sessionId) {
        sessions.firstOrNull { it.hostId == hostId && it.sessionId == sessionId }
    }
    val hostSummary = remember(hosts, hostId) {
        hosts.firstOrNull { it.id == hostId }
    }
    val hostById = remember(hosts) { hosts.associateBy { it.id } }
    val siblingSessions = remember(sessions, currentSession, hostId) {
        val projId = currentSession?.projectId
        if (projId != null) {
            sessions.filter { it.hostId == hostId && it.projectId == projId }
        } else {
            emptyList()
        }
    }
    val currentSiblingIndex = remember(siblingSessions, sessionId) {
        siblingSessions.indexOfFirst { it.sessionId == sessionId }
    }

    val isReadOnly = helloInfo?.permissionTier == MobilePermissionTier.READ_ONLY ||
        (helloInfo == null && activeGateway?.isReadOnly == true)
    val isExited = activeTerminal?.exited ?: currentSession?.exited ?: false
    val controlledBy = activeTerminal?.controlledBy ?: MobileResizeController.UNCONTROLLED
    val isRemoteDesktopLocked = controlledBy == MobileResizeController.REMOTE_DESKTOP
    val displayMode = activeTerminal?.displayMode ?: TerminalDisplayMode.FOLLOW_DESKTOP
    var isScrolledBack by remember(hostId, sessionId, runtimeId, displayMode == TerminalDisplayMode.TEXT_READER) {
        mutableStateOf(false)
    }
    val inputMode = if (isReadOnly) {
        TerminalInputMode.COMPOSER
    } else {
        activeTerminal?.inputMode ?: TerminalInputMode.COMPOSER
    }
    val canWrite = !isReadOnly && isOnline && !isExited && activeTerminal?.attaching == false
    val canFit = canWrite && !isRemoteDesktopLocked && displayMode == TerminalDisplayMode.MOBILE_FIT
    var fitGrid by remember(hostId, sessionId, runtimeId, displayMode) { mutableStateOf<Pair<Int, Int>?>(null) }
    LaunchedEffect(hostId, sessionId, runtimeId, canFit, fitGrid) {
        val (cols, rows) = fitGrid ?: return@LaunchedEffect
        if (!canFit || (activeTerminal?.cols == cols && activeTerminal.rows == rows)) return@LaunchedEffect
        // IME animations, multiline drafts and pinch gestures produce intermediate grids.
        delay(150)
        viewModel.requestMobileFitResize(cols, rows)
    }

    val hostName = hostSummary?.name ?: hostId
    val displayMeta = remember(currentSession) { resolveSessionDisplayMeta(currentSession) }
    val statusDotColor = when {
        !isOnline -> WakuStatusColors.Warning
        currentSession?.failedExitCode != null -> WakuStatusColors.Error
        currentSession?.needsAttention == true -> WakuStatusColors.Attention
        isExited -> WakuStatusColors.Exited
        else -> WakuStatusColors.Online
    }

    val draftKey = sessionKey(hostId, sessionId)
    val draftText = composerDrafts[draftKey].orEmpty()
    fun isSlashQuery(text: String) = text.length <= 16 && text.startsWith("/") && text.none(Char::isWhitespace)
    var showSlashPalette by remember(draftKey) { mutableStateOf(isSlashQuery(draftText)) }
    val canSubmit = canWrite && draftText.isNotBlank() && activeTerminal?.uploadingAttachment != true
    var showAttachmentMenu by remember { mutableStateOf(false) }
    var pendingPhoto by rememberSaveable(hostId, sessionId) { mutableStateOf<String?>(null) }

    val slashVisible = inputMode == TerminalInputMode.COMPOSER && canWrite && showSlashPalette

    fun photoUri(file: File) = FileProvider.getUriForFile(context, "${context.packageName}.photos", file)
    val takePicture = rememberLauncherForActivityResult(ActivityResultContracts.TakePicture()) { success ->
        val file = pendingPhoto?.let { File(it) } ?: return@rememberLauncherForActivityResult
        pendingPhoto = null
        if (success) {
            viewModel.uploadImageAttachment(context.contentResolver, photoUri(file), hostId, sessionId, file)
        } else {
            file.delete()
        }
    }
    fun launchCamera() {
        try {
            val dir = File(context.cacheDir, "camera").apply { mkdirs() }
            val file = File.createTempFile("photo-", ".jpg", dir)
            pendingPhoto = file.path
            takePicture.launch(photoUri(file))
        } catch (_: Exception) {
            pendingPhoto?.let { File(it).delete() }
            pendingPhoto = null
            Toast.makeText(context, "无法打开相机", Toast.LENGTH_SHORT).show()
        }
    }
    val cameraPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        if (it) launchCamera()
    }
    val imagePickerLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.PickVisualMedia(),
    ) { uri ->
        if (uri != null) {
            viewModel.uploadImageAttachment(
                contentResolver = context.contentResolver,
                uri = uri,
                hostId = hostId,
                sessionId = sessionId,
            )
        }
    }

    fun stepSiblingPane(delta: Int) {
        if (siblingSessions.size <= 1 || currentSiblingIndex < 0) return
        val nextIndex = (currentSiblingIndex + delta).mod(siblingSessions.size)
        val target = siblingSessions[nextIndex]
        if (target.sessionId != sessionId) {
            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
            onSwitchSession(target.hostId, target.sessionId, target.runtimeId)
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(WakuStatusColors.TerminalBackground)
            .statusBarsPadding()
            .navigationBarsPadding()
            .imePadding(),
    ) {
        // 1. Ultra-compact 48dp single-row Top Chrome (collapsible in Zen Mode)
        AnimatedVisibility(
            visible = !zenMode,
            enter = slideInVertically { -it } + fadeIn(),
            exit = slideOutVertically { -it } + fadeOut(),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(WakuStatusColors.TerminalChrome),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .padding(horizontal = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    IconButton(
                        onClick = onBack,
                        modifier = Modifier.size(40.dp),
                    ) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                            contentDescription = "返回",
                            tint = WakuStatusColors.TerminalForeground,
                            modifier = Modifier.size(20.dp),
                        )
                    }

                    // Tappable & swipeable session title + pane indicator
                    Column(
                        modifier = Modifier
                            .weight(1f)
                            .clip(RoundedCornerShape(10.dp))
                            .semantics {
                                if (siblingSessions.size > 1 && currentSiblingIndex >= 0) {
                                    stateDescription = "分屏 ${currentSiblingIndex + 1}，共 ${siblingSessions.size} 个"
                                }
                            }
                            .clickable(onClickLabel = "切换会话") { showSessionSheet = true }
                            .pointerInput(siblingSessions, currentSiblingIndex) {
                                if (siblingSessions.size <= 1) return@pointerInput
                                val threshold = 36.dp.toPx()
                                var dragTotal = 0f
                                detectHorizontalDragGestures(
                                    onDragStart = { dragTotal = 0f },
                                    onDragEnd = {
                                        if (dragTotal < -threshold) {
                                            stepSiblingPane(1)
                                        } else if (dragTotal > threshold) {
                                            stepSiblingPane(-1)
                                        }
                                    },
                                    onHorizontalDrag = { _, dragAmount ->
                                        dragTotal += dragAmount
                                    },
                                )
                            }
                            .padding(horizontal = 6.dp, vertical = 4.dp),
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(7.dp)
                                    .clip(CircleShape)
                                    .background(statusDotColor),
                            )
                            Text(
                                text = displayMeta.primaryTitle,
                                color = WakuStatusColors.TerminalForeground,
                                style = MaterialTheme.typography.titleMedium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f, fill = false),
                            )
                            if (sessions.size > 1) {
                                Icon(
                                    imageVector = Icons.Rounded.KeyboardArrowDown,
                                    contentDescription = "切换会话",
                                    tint = WakuStatusColors.TerminalMuted,
                                    modifier = Modifier.size(16.dp),
                                )
                            }
                        }

                        val processPrefix = displayMeta.processLabel?.let { "$it · " }.orEmpty()
                        val dimsText = activeTerminal?.let { " · ${it.cols}×${it.rows}" }.orEmpty()
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Text(
                                text = "$processPrefix$hostName",
                                modifier = Modifier.weight(1f, fill = false),
                                color = WakuStatusColors.TerminalMuted,
                                fontSize = 11.sp,
                                lineHeight = 14.sp,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                text = dimsText,
                                color = WakuStatusColors.TerminalMuted,
                                fontSize = 11.sp,
                                lineHeight = 14.sp,
                                maxLines = 1,
                            )
                        }
                    }

                    // Compact 1-tap Display Mode pill (replaces entire 48dp DisplayModeStrip!)
                    Box {
                        val modeIcon = when (displayMode) {
                            TerminalDisplayMode.FOLLOW_DESKTOP -> Icons.Rounded.DesktopWindows
                            TerminalDisplayMode.MOBILE_FIT -> Icons.Rounded.Smartphone
                            TerminalDisplayMode.TEXT_READER -> Icons.AutoMirrored.Rounded.Subject
                        }
                        Surface(
                            onClick = { showModeMenu = true },
                            shape = RoundedCornerShape(10.dp),
                            color = if (displayMode == TerminalDisplayMode.MOBILE_FIT) {
                                Color(0xFF1B2B4B)
                            } else {
                                WakuStatusColors.TerminalChromeElevated
                            },
                            modifier = Modifier.height(30.dp),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Icon(
                                    imageVector = modeIcon,
                                    contentDescription = "显示模式",
                                    tint = if (displayMode == TerminalDisplayMode.MOBILE_FIT) {
                                        MaterialTheme.colorScheme.primary
                                    } else {
                                        WakuStatusColors.TerminalForeground
                                    },
                                    modifier = Modifier.size(14.dp),
                                )
                                Text(
                                    text = displayMode.shortLabel,
                                    color = if (displayMode == TerminalDisplayMode.MOBILE_FIT) {
                                        Color(0xFFD6E4FF)
                                    } else {
                                        WakuStatusColors.TerminalForeground
                                    },
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Medium,
                                )
                            }
                        }

                        DropdownMenu(
                            expanded = showModeMenu,
                            onDismissRequest = { showModeMenu = false },
                        ) {
                            TerminalDisplayMode.entries.forEach { mode ->
                                val isMobileFit = mode == TerminalDisplayMode.MOBILE_FIT
                                val enabled = !isMobileFit || (!isRemoteDesktopLocked && canWrite)
                                val icon = when (mode) {
                                    TerminalDisplayMode.FOLLOW_DESKTOP -> Icons.Rounded.DesktopWindows
                                    TerminalDisplayMode.MOBILE_FIT ->
                                        if (isRemoteDesktopLocked) Icons.Rounded.Lock else Icons.Rounded.Smartphone
                                    TerminalDisplayMode.TEXT_READER -> Icons.AutoMirrored.Rounded.Subject
                                }
                                DropdownMenuItem(
                                    enabled = enabled,
                                    leadingIcon = {
                                        Icon(icon, contentDescription = null, modifier = Modifier.size(18.dp))
                                    },
                                    trailingIcon = {
                                        if (displayMode == mode) {
                                            Icon(
                                                Icons.Rounded.Check,
                                                contentDescription = null,
                                                tint = MaterialTheme.colorScheme.primary,
                                                modifier = Modifier.size(18.dp),
                                            )
                                        }
                                    },
                                    text = {
                                        Column {
                                            Text(mode.label, style = MaterialTheme.typography.bodyMedium)
                                            if (isMobileFit) {
                                                Text(
                                                    when {
                                                        isRemoteDesktopLocked -> "桌面端已锁定尺寸"
                                                        isReadOnly -> "只读设备无法调整尺寸"
                                                        else -> "随屏幕和键盘调整终端行列"
                                                    },
                                                    style = MaterialTheme.typography.bodySmall,
                                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                                )
                                            }
                                        }
                                    },
                                    onClick = {
                                        showModeMenu = false
                                        viewModel.setDisplayMode(mode)
                                    },
                                )
                            }
                        }
                    }

                    // Overflow menu: font size stepper, Zen mode, Close terminal
                    Box {
                        IconButton(
                            onClick = { showMoreMenu = true },
                            modifier = Modifier.size(38.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.MoreVert,
                                contentDescription = "更多",
                                tint = WakuStatusColors.TerminalMuted,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                        DropdownMenu(
                            expanded = showMoreMenu,
                            onDismissRequest = { showMoreMenu = false },
                        ) {
                            // Inline font size stepper
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 12.dp, vertical = 6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Text("字号", style = MaterialTheme.typography.bodyMedium)
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                                ) {
                                    IconButton(
                                        onClick = {
                                            val next = (preferences.fontSizeSp - 1)
                                                .coerceAtLeast(AppPreferences.MIN_FONT_SIZE_SP)
                                            viewModel.setFontSizeSp(next)
                                            zoomHudTick++
                                        },
                                        enabled = preferences.fontSizeSp > AppPreferences.MIN_FONT_SIZE_SP,
                                        modifier = Modifier.size(30.dp),
                                    ) {
                                        Icon(Icons.Rounded.Remove, contentDescription = "缩小字体", modifier = Modifier.size(16.dp))
                                    }
                                    Text(
                                        text = "${preferences.fontSizeSp}sp",
                                        fontFamily = WakuMonoFontFamily,
                                        fontSize = 12.sp,
                                    )
                                    IconButton(
                                        onClick = {
                                            val next = (preferences.fontSizeSp + 1)
                                                .coerceAtMost(AppPreferences.MAX_FONT_SIZE_SP)
                                            viewModel.setFontSizeSp(next)
                                            zoomHudTick++
                                        },
                                        enabled = preferences.fontSizeSp < AppPreferences.MAX_FONT_SIZE_SP,
                                        modifier = Modifier.size(30.dp),
                                    ) {
                                        Icon(Icons.Rounded.Add, contentDescription = "放大字体", modifier = Modifier.size(16.dp))
                                    }
                                }
                            }
                            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                            DropdownMenuItem(
                                text = { Text("沉浸全屏") },
                                leadingIcon = {
                                    Icon(Icons.Rounded.Fullscreen, contentDescription = null, modifier = Modifier.size(18.dp))
                                },
                                onClick = {
                                    showMoreMenu = false
                                    zenMode = true
                                },
                            )
                            if (!isReadOnly) {
                                DropdownMenuItem(
                                    text = { Text("关闭终端", color = MaterialTheme.colorScheme.error) },
                                    leadingIcon = {
                                        Icon(
                                            Icons.Rounded.Close,
                                            contentDescription = null,
                                            tint = MaterialTheme.colorScheme.error,
                                            modifier = Modifier.size(18.dp),
                                        )
                                    },
                                    onClick = {
                                        showMoreMenu = false
                                        showCloseConfirmDialog = true
                                    },
                                )
                            }
                        }
                    }
                }

                // Subtle pane progress indicator dots when a project has multiple split panes
                if (siblingSessions.size > 1) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(top = 1.dp, bottom = 5.dp),
                        horizontalArrangement = Arrangement.Center,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        siblingSessions.forEachIndexed { idx, sibling ->
                            val selected = idx == currentSiblingIndex
                            Box(
                                modifier = Modifier
                                    .padding(horizontal = 2.dp)
                                    .size(width = if (selected) 14.dp else 5.dp, height = 3.dp)
                                    .clip(CircleShape)
                                    .background(
                                        when {
                                            selected -> MaterialTheme.colorScheme.primary
                                            sibling.needsAttention -> WakuStatusColors.Attention
                                            else -> WakuStatusColors.TerminalHairline
                                        },
                                    ),
                            )
                        }
                    }
                }

                HorizontalDivider(thickness = 0.5.dp, color = WakuStatusColors.TerminalHairline)
            }
        }

        // 2. Slim transient status banners (only when offline or read-only)
        if (!isOnline) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(Color(0xFF2D2212))
                    .padding(horizontal = 12.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.SyncProblem,
                    contentDescription = null,
                    tint = WakuStatusColors.Warning,
                    modifier = Modifier.size(14.dp),
                )
                val bannerText = when (connectionState) {
                    is ConnectionState.Reconnecting -> "正在重连…（输入已暂停）"
                    is ConnectionState.AuthFailed -> "认证失败，请重新配对"
                    is ConnectionState.UpgradeRequired -> "需要升级客户端版本"
                    else -> "连接已断开，正在重连…"
                }
                Text(
                    text = bannerText,
                    style = MaterialTheme.typography.labelMedium,
                    color = Color(0xFFFFE0B2),
                )
            }
        }

        if (isReadOnly) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(Color(0xFF182436))
                    .padding(horizontal = 12.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(
                    imageVector = Icons.Rounded.Visibility,
                    contentDescription = null,
                    tint = MaterialTheme.colorScheme.primary,
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = "只读模式 · 仅可实时查看终端输出",
                    style = MaterialTheme.typography.labelMedium,
                    color = Color(0xFFD6E4FF),
                )
            }
        }

        // 3. Full-bleed Terminal Viewport / Text Reader
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f)
                .background(WakuStatusColors.TerminalBackground),
        ) {
            if (activeTerminal == null) {
                if (isOnline) {
                    Button(
                        onClick = { viewModel.attachToSession(hostId, sessionId, runtimeId) },
                        shape = RoundedCornerShape(12.dp),
                        modifier = Modifier.align(Alignment.Center),
                    ) { Text("重新连接会话") }
                }
            } else if (displayMode == TerminalDisplayMode.TEXT_READER) {
                val transcriptText by bridge.transcriptText.collectAsStateWithLifecycle(initialValue = "")
                TextReaderPane(
                    text = transcriptText,
                    fontSizeSp = preferences.fontSizeSp,
                    onCopyLast = {
                        val last = extractLastBlock(transcriptText)
                        if (last.isNotBlank()) {
                            copyToClipboard(context, last)
                            Toast.makeText(context, "已复制最近输出", Toast.LENGTH_SHORT).show()
                        }
                    },
                    onCopyAll = {
                        copyToClipboard(context, transcriptText)
                        Toast.makeText(context, "已复制全部文本", Toast.LENGTH_SHORT).show()
                    },
                    modifier = Modifier.fillMaxSize(),
                )
            } else {
                TerminalCanvasView(
                    bridge = bridge,
                    baseFontSizeSp = preferences.fontSizeSp,
                    displayMode = displayMode,
                    inputMode = inputMode,
                    canWrite = canWrite,
                    ctrlLatched = ctrlLatched,
                    altLatched = altLatched,
                    jumpToBottomToken = jumpToBottomToken,
                    onConsumeLatchedModifiers = {
                        ctrlLatched = false
                        altLatched = false
                    },
                    onSendRawBytes = { bytes ->
                        viewModel.sendRawBytes(hostId, sessionId, runtimeId, bytes)
                    },
                    onMobileFitGridChanged = { cols, rows -> fitGrid = cols to rows },
                    onFontSizeScaled = { nextSp ->
                        viewModel.setFontSizeSp(nextSp)
                        zoomHudTick++
                    },
                    onScrolledBackChanged = { scrolled ->
                        isScrolledBack = scrolled
                    },
                    modifier = Modifier.fillMaxSize(),
                )
            }

            // Syncing subtle badge
            if (activeTerminal?.attaching == true) {
                Surface(
                    color = WakuStatusColors.TerminalChromeElevated.copy(alpha = 0.92f),
                    shape = RoundedCornerShape(20.dp),
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(10.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        CircularProgressIndicator(
                            strokeWidth = 2.dp,
                            color = MaterialTheme.colorScheme.primary,
                            modifier = Modifier.size(12.dp),
                        )
                        Text(
                            text = "同步中…",
                            color = WakuStatusColors.TerminalForeground,
                            fontSize = 11.sp,
                        )
                    }
                }
            }

            // Zen Mode subtle exit button
            if (zenMode) {
                Surface(
                    onClick = { zenMode = false },
                    color = WakuStatusColors.TerminalChromeElevated.copy(alpha = 0.78f),
                    shape = CircleShape,
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(10.dp)
                        .size(34.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Rounded.FullscreenExit,
                            contentDescription = "退出全屏",
                            tint = WakuStatusColors.TerminalForeground,
                            modifier = Modifier.size(18.dp),
                        )
                    }
                }
            }

            // Pinch-to-Zoom transient HUD pill
            androidx.compose.animation.AnimatedVisibility(
                visible = zoomHudVisible,
                enter = fadeIn(),
                exit = fadeOut(),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = 12.dp),
            ) {
                Surface(
                    color = WakuStatusColors.TerminalChromeElevated.copy(alpha = 0.92f),
                    shape = RoundedCornerShape(20.dp),
                ) {
                    val gridSuffix = activeTerminal?.let { " · ${it.cols}×${it.rows}" }.orEmpty()
                    Text(
                        text = "${preferences.fontSizeSp}sp$gridSuffix",
                        color = WakuStatusColors.TerminalForeground,
                        fontFamily = WakuMonoFontFamily,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Medium,
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 5.dp),
                    )
                }
            }

            // Floating Jump-to-Bottom pill when scrolled up in history
            androidx.compose.animation.AnimatedVisibility(
                visible = isScrolledBack && displayMode != TerminalDisplayMode.TEXT_READER,
                enter = fadeIn() + slideInVertically { it / 2 },
                exit = fadeOut() + slideOutVertically { it / 2 },
                modifier = Modifier
                    .align(Alignment.BottomEnd)
                    .padding(12.dp),
            ) {
                Surface(
                    onClick = {
                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        jumpToBottomToken++
                        isScrolledBack = false
                    },
                    color = WakuStatusColors.TerminalChromeElevated.copy(alpha = 0.94f),
                    shape = RoundedCornerShape(20.dp),
                    shadowElevation = 4.dp,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 7.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.ArrowDownward,
                            contentDescription = null,
                            tint = MaterialTheme.colorScheme.primary,
                            modifier = Modifier.size(15.dp),
                        )
                        Text(
                            text = "回到光标",
                            color = WakuStatusColors.TerminalForeground,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                        )
                    }
                }
            }
        }

        // 4. Unified Borderless Bottom Input Dock (hidden for ReadOnly)
        if (!isReadOnly) {
            HorizontalDivider(thickness = 0.5.dp, color = WakuStatusColors.TerminalHairline)

            if (inputMode == TerminalInputMode.COMPOSER) {
                // Contextual Slash Command quick strip
                AnimatedVisibility(visible = slashVisible) {
                    SlashCommandStrip(
                        query = if (isSlashQuery(draftText)) draftText else "",
                        customSlashMacros = preferences.customMacros.filter { it.payload.trim().startsWith("/") },
                        onSelectCommand = { cmd ->
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            showSlashPalette = false
                            // Keep an unrelated draft intact. A partial slash command becomes
                            // the submitted draft so an offline failure leaves it available.
                            if (isSlashQuery(draftText)) viewModel.updateComposerDraft(hostId, sessionId, cmd)
                            viewModel.sendComposerMessage(
                                hostId = hostId,
                                sessionId = sessionId,
                                runtimeId = runtimeId,
                                text = cmd,
                                bracketedPaste = true,
                            )
                        },
                        onClose = { showSlashPalette = false },
                    )
                }

                // Compact AI Quick-Action bar
                ComposerQuickActionsBar(
                    enabled = canWrite,
                    cursorAppMode = cursorAppMode,
                    customMacros = preferences.customMacros,
                    onSendRaw = { bytes ->
                        viewModel.sendRawBytes(hostId, sessionId, runtimeId, bytes)
                    },
                    onRunMacro = { macro ->
                        viewModel.runQuickMacro(hostId, sessionId, runtimeId, macro)
                    },
                    onToggleSlashPalette = {
                        showSlashPalette = !showSlashPalette
                    },
                )

                // Sleek unified borderless Chat Composer bar
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(WakuStatusColors.TerminalChrome)
                        .padding(start = 8.dp, end = 8.dp, top = 2.dp, bottom = 8.dp),
                    verticalAlignment = Alignment.Bottom,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    // Image / Camera attachment trigger
                    Box {
                        Surface(
                            onClick = { showAttachmentMenu = true },
                            enabled = canWrite && activeTerminal?.uploadingAttachment != true,
                            shape = CircleShape,
                            color = WakuStatusColors.TerminalChromeElevated,
                            modifier = Modifier.size(44.dp),
                        ) {
                            Box(contentAlignment = Alignment.Center) {
                                if (activeTerminal?.uploadingAttachment == true) {
                                    CircularProgressIndicator(
                                        strokeWidth = 2.dp,
                                        color = MaterialTheme.colorScheme.primary,
                                        modifier = Modifier.size(18.dp),
                                    )
                                } else {
                                    Icon(
                                        imageVector = Icons.Rounded.Image,
                                        contentDescription = "附加图片",
                                        tint = WakuStatusColors.TerminalMuted,
                                        modifier = Modifier.size(19.dp),
                                    )
                                }
                            }
                        }
                        DropdownMenu(
                            expanded = showAttachmentMenu && canWrite,
                            onDismissRequest = { showAttachmentMenu = false },
                        ) {
                            DropdownMenuItem(
                                text = { Text("从相册选择") },
                                leadingIcon = { Icon(Icons.Rounded.Image, null, modifier = Modifier.size(18.dp)) },
                                onClick = {
                                    showAttachmentMenu = false
                                    imagePickerLauncher.launch(
                                        PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly),
                                    )
                                },
                            )
                            DropdownMenuItem(
                                text = { Text("拍照上传") },
                                leadingIcon = { Icon(Icons.Rounded.CameraAlt, null, modifier = Modifier.size(18.dp)) },
                                onClick = {
                                    showAttachmentMenu = false
                                    if (ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                                        PackageManager.PERMISSION_GRANTED
                                    ) launchCamera() else cameraPermission.launch(Manifest.permission.CAMERA)
                                },
                            )
                        }
                    }

                    // Pill input field (much tighter & cleaner than M3 OutlinedTextField)
                    Row(
                        modifier = Modifier
                            .weight(1f)
                            .clip(RoundedCornerShape(22.dp))
                            .background(WakuStatusColors.TerminalChromeElevated)
                            .padding(end = 2.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        BasicTextField(
                            value = draftText,
                            onValueChange = { next ->
                                showSlashPalette = isSlashQuery(next)
                                viewModel.updateComposerDraft(hostId, sessionId, next)
                            },
                            enabled = !isExited,
                            maxLines = 4,
                            textStyle = TextStyle(
                                color = WakuStatusColors.TerminalForeground,
                                fontSize = 14.sp,
                                lineHeight = 20.sp,
                            ),
                            cursorBrush = SolidColor(Color(0xFF93B8FF)),
                            modifier = Modifier.weight(1f),
                            decorationBox = { field ->
                                Box(
                                    modifier = Modifier.fillMaxWidth().heightIn(min = 44.dp)
                                        .padding(start = 14.dp, top = 10.dp, bottom = 10.dp),
                                    contentAlignment = Alignment.CenterStart,
                                ) {
                                    if (draftText.isEmpty()) {
                                        Text(
                                            text = if (isExited) "会话已退出" else "输入指令或 / 命令…",
                                            color = WakuStatusColors.TerminalMuted,
                                            fontSize = 14.sp,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                    field()
                                }
                            },
                        )

                        // Compact inline Direct PTY toggle inside input pill
                        IconButton(
                            onClick = {
                                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                showSlashPalette = false
                                viewModel.setInputMode(TerminalInputMode.DIRECT_PTY)
                            },
                            enabled = canWrite,
                            modifier = Modifier.size(44.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Keyboard,
                                contentDescription = "切换到直连键盘",
                                tint = WakuStatusColors.TerminalMuted,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                    }

                    // Smart Submit / Quick-Enter circular button
                    val hasText = draftText.isNotBlank()
                    val actionEnabled = if (hasText) canSubmit else canWrite
                    Surface(
                        onClick = {
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            showSlashPalette = false
                            if (hasText) {
                                viewModel.sendComposerMessage(
                                    hostId = hostId,
                                    sessionId = sessionId,
                                    runtimeId = runtimeId,
                                    text = draftText,
                                    bracketedPaste = true,
                                )
                            } else {
                                viewModel.sendRawBytes(
                                    hostId,
                                    sessionId,
                                    runtimeId,
                                    byteArrayOf('\r'.code.toByte()),
                                )
                            }
                        },
                        enabled = actionEnabled,
                        shape = CircleShape,
                        color = when {
                            !actionEnabled -> WakuStatusColors.TerminalChromeElevated
                            hasText -> MaterialTheme.colorScheme.primary
                            else -> Color(0xFF1E2D4A)
                        },
                        modifier = Modifier.size(44.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            Icon(
                                imageVector = if (hasText) {
                                    Icons.AutoMirrored.Rounded.Send
                                } else {
                                    Icons.AutoMirrored.Rounded.KeyboardReturn
                                },
                                contentDescription = if (hasText) "发送" else "回车确认",
                                tint = when {
                                    !actionEnabled -> WakuStatusColors.TerminalMuted.copy(alpha = 0.35f)
                                    hasText -> MaterialTheme.colorScheme.onPrimary
                                    else -> Color(0xFF93B8FF)
                                },
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    }
                }
            } else {
                // Single-row Direct PTY dock (zero wasted footer row!)
                DirectPtyExtraKeysBar(
                    enabled = canWrite,
                    ctrlLatched = ctrlLatched,
                    altLatched = altLatched,
                    cursorAppMode = cursorAppMode,
                    onToggleCtrl = { ctrlLatched = !ctrlLatched },
                    onToggleAlt = { altLatched = !altLatched },
                    onSendRaw = { bytes ->
                        ctrlLatched = false
                        altLatched = false
                        viewModel.sendRawBytes(hostId, sessionId, runtimeId, bytes)
                    },
                    onPasteClipboard = {
                        val pasted = readFromClipboard(context)
                        if (!pasted.isNullOrEmpty()) {
                            val sanitized = pasted.replace("\u001B[201~", "")
                            val wrapped = "\u001B[200~$sanitized\u001B[201~"
                            viewModel.sendRawBytes(
                                hostId,
                                sessionId,
                                runtimeId,
                                wrapped.toByteArray(StandardCharsets.UTF_8),
                            )
                        }
                    },
                    onSwitchToComposer = {
                        ctrlLatched = false
                        altLatched = false
                        viewModel.setInputMode(TerminalInputMode.COMPOSER)
                    },
                )
            }
        }
    }

    // Bottom Sheet Session & Pane Switcher
    if (showSessionSheet) {
        SessionSwitcherSheet(
            currentHostId = hostId,
            currentSessionId = sessionId,
            siblingSessions = siblingSessions,
            allSessions = sessions,
            hostById = hostById,
            onSelectSession = { target ->
                showSessionSheet = false
                if (target.hostId != hostId || target.sessionId != sessionId) {
                    onSwitchSession(target.hostId, target.sessionId, target.runtimeId)
                }
            },
            onDismiss = { showSessionSheet = false },
        )
    }

    if (showCloseConfirmDialog) {
        AlertDialog(
            onDismissRequest = { showCloseConfirmDialog = false },
            title = { Text("关闭终端？") },
            text = {
                Text(
                    "将终止 $hostName 上的「${displayMeta.primaryTitle}」，其中正在运行的 CLI 进程也会退出。",
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        showCloseConfirmDialog = false
                        viewModel.closeTerminal(hostId, sessionId, runtimeId) {
                            onBack()
                        }
                    },
                    colors = ButtonDefaults.buttonColors(
                        containerColor = MaterialTheme.colorScheme.error,
                        contentColor = MaterialTheme.colorScheme.onError,
                    ),
                ) {
                    Text("关闭终端")
                }
            },
            dismissButton = {
                TextButton(onClick = { showCloseConfirmDialog = false }) {
                    Text("取消")
                }
            },
        )
    }
}

@Composable
private fun SlashCommandStrip(
    query: String,
    customSlashMacros: List<com.waku.mobile.data.QuickActionMacro>,
    onSelectCommand: (String) -> Unit,
    onClose: () -> Unit,
) {
    val allItems = remember(customSlashMacros) {
        val custom = customSlashMacros.map { BuiltinSlashCommand(it.payload.trim(), it.label) }
        val seen = custom.map { it.command }.toSet()
        custom + BUILTIN_SLASH_COMMANDS.filterNot { it.command in seen }
    }
    val filtered = remember(allItems, query) {
        if (query.isBlank() || query == "/") {
            allItems
        } else {
            allItems.filter { it.command.startsWith(query, ignoreCase = true) }
        }
    }
    if (filtered.isEmpty()) return

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(WakuStatusColors.TerminalChromeElevated)
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 10.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        filtered.forEach { item ->
            Surface(
                onClick = { onSelectCommand(item.command) },
                shape = RoundedCornerShape(10.dp),
                color = Color(0xFF1D2B45),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Text(
                        text = item.command,
                        color = Color(0xFF93B8FF),
                        fontFamily = WakuMonoFontFamily,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = item.description,
                        color = WakuStatusColors.TerminalMuted,
                        fontSize = 11.sp,
                    )
                }
            }
        }
        Surface(
            onClick = onClose,
            shape = CircleShape,
            color = WakuStatusColors.TerminalKeySurface,
            modifier = Modifier.size(28.dp),
        ) {
            Box(contentAlignment = Alignment.Center) {
                Icon(
                    imageVector = Icons.Rounded.Close,
                    contentDescription = "收起命令栏",
                    tint = WakuStatusColors.TerminalMuted,
                    modifier = Modifier.size(14.dp),
                )
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SessionSwitcherSheet(
    currentHostId: String,
    currentSessionId: String,
    siblingSessions: List<MobileSessionSummary>,
    allSessions: List<MobileSessionSummary>,
    hostById: Map<String, MobileHostSummary>,
    onSelectSession: (MobileSessionSummary) -> Unit,
    onDismiss: () -> Unit,
) {
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val siblingIds = remember(siblingSessions) {
        siblingSessions.map { it.hostId to it.sessionId }.toSet()
    }
    val otherSessions = remember(allSessions, siblingIds) {
        allSessions.filterNot { (it.hostId to it.sessionId) in siblingIds }
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = WakuStatusColors.TerminalChrome,
        contentColor = WakuStatusColors.TerminalForeground,
    ) {
        LazyColumn(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp),
            contentPadding = PaddingValues(bottom = 28.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (siblingSessions.isNotEmpty()) {
                item(key = "hdr-siblings") {
                    Text(
                        text = if (siblingSessions.size > 1) "当前项目分屏 (${siblingSessions.size})" else "当前会话",
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.primary,
                        modifier = Modifier.padding(bottom = 2.dp),
                    )
                }
                items(
                    items = siblingSessions,
                    key = { "sib-${it.hostId}-${it.sessionId}" },
                ) { session ->
                    SheetSessionRow(
                        session = session,
                        hostName = hostById[session.hostId]?.name ?: session.hostId,
                        selected = session.hostId == currentHostId && session.sessionId == currentSessionId,
                        onClick = { onSelectSession(session) },
                    )
                }
            }

            if (otherSessions.isNotEmpty()) {
                item(key = "hdr-others") {
                    Spacer(modifier = Modifier.height(6.dp))
                    Text(
                        text = "其他活跃终端 (${otherSessions.size})",
                        style = MaterialTheme.typography.labelMedium,
                        color = WakuStatusColors.TerminalMuted,
                        modifier = Modifier.padding(bottom = 2.dp),
                    )
                }
                items(
                    items = otherSessions,
                    key = { "oth-${it.hostId}-${it.sessionId}" },
                ) { session ->
                    SheetSessionRow(
                        session = session,
                        hostName = hostById[session.hostId]?.name ?: session.hostId,
                        selected = session.hostId == currentHostId && session.sessionId == currentSessionId,
                        onClick = { onSelectSession(session) },
                    )
                }
            }
        }
    }
}

@Composable
private fun SheetSessionRow(
    session: MobileSessionSummary,
    hostName: String,
    selected: Boolean,
    onClick: () -> Unit,
) {
    val meta = remember(session) { resolveSessionDisplayMeta(session) }
    val dotColor = when {
        session.failedExitCode != null -> WakuStatusColors.Error
        session.needsAttention -> WakuStatusColors.Attention
        session.exited -> WakuStatusColors.Exited
        else -> WakuStatusColors.Online
    }
    Surface(
        onClick = onClick,
        shape = RoundedCornerShape(12.dp),
        color = if (selected) Color(0xFF1B2B4B) else WakuStatusColors.TerminalChromeElevated,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Box(
                    modifier = Modifier
                        .size(8.dp)
                        .clip(CircleShape)
                        .background(dotColor),
                )
                Text(
                    text = meta.primaryTitle,
                    color = WakuStatusColors.TerminalForeground,
                    style = MaterialTheme.typography.titleSmall,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                session.groupLabel?.takeIf { it.isNotBlank() }?.let { group ->
                    Text(
                        text = group,
                        color = WakuStatusColors.TerminalMuted,
                        fontFamily = WakuMonoFontFamily,
                        fontSize = 11.sp,
                    )
                }
                if (selected) {
                    Icon(
                        imageVector = Icons.Rounded.Check,
                        contentDescription = "当前",
                        tint = MaterialTheme.colorScheme.primary,
                        modifier = Modifier.size(16.dp),
                    )
                }
            }
            val sub = buildString {
                meta.processLabel?.let { append("$it · ") }
                append(hostName)
                if (meta.compactCwd.isNotBlank()) append(" · ${meta.compactCwd}")
            }
            Text(
                text = sub,
                color = WakuStatusColors.TerminalMuted,
                fontSize = 11.sp,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            session.lastOutputPreview?.takeIf { it.isNotBlank() }?.let { preview ->
                Text(
                    text = preview.trim(),
                    color = WakuStatusColors.TerminalForeground.copy(alpha = 0.72f),
                    fontFamily = WakuMonoFontFamily,
                    fontSize = 11.sp,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@Composable
private fun TextReaderPane(
    text: String,
    fontSizeSp: Int,
    onCopyLast: () -> Unit,
    onCopyAll: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val scrollState = rememberScrollState()
    LaunchedEffect(Unit) {
        scrollState.scrollTo(scrollState.maxValue)
    }

    Column(
        modifier = modifier.background(WakuStatusColors.TerminalBackground),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(WakuStatusColors.TerminalChrome)
                .padding(horizontal = 12.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "阅读模式 · 长按自由选字",
                style = MaterialTheme.typography.bodySmall,
                color = WakuStatusColors.TerminalMuted,
            )
            Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                TextButton(
                    onClick = onCopyLast,
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                ) {
                    Text("复制末段", style = MaterialTheme.typography.labelMedium)
                }
                TextButton(
                    onClick = onCopyAll,
                    contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                ) {
                    Icon(
                        imageVector = Icons.Rounded.ContentCopy,
                        contentDescription = null,
                        modifier = Modifier.size(14.dp),
                    )
                    Spacer(modifier = Modifier.width(4.dp))
                    Text("复制全部", style = MaterialTheme.typography.labelMedium)
                }
            }
        }

        SelectionContainer(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f)
                .verticalScroll(scrollState)
                .padding(horizontal = 14.dp, vertical = 12.dp),
        ) {
            Text(
                text = text.ifEmpty { "(暂无终端输出)" },
                style = MaterialTheme.typography.bodyMedium.copy(
                    fontFamily = WakuMonoFontFamily,
                    fontSize = (fontSizeSp + 1).sp,
                    lineHeight = (fontSizeSp + 8).sp,
                ),
                color = WakuStatusColors.TerminalForeground,
            )
        }
    }
}

private fun copyToClipboard(context: Context, text: String) {
    val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        ?: return
    clipboard.setPrimaryClip(ClipData.newPlainText("Narel CLI Transcript", text))
}

private fun readFromClipboard(context: Context): String? {
    val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        ?: return null
    val clip = clipboard.primaryClip ?: return null
    if (clip.itemCount <= 0) return null
    return clip.getItemAt(0).coerceToText(context)?.toString()
}
